//! `/v1/code/agents`: device login, machines, the daemon link, the state snapshot, the event
//! stream and commands (docs/code/http-api.md, "Agents").

use super::ApiRouter;
use super::reads::{What, reads};
use super::share;
use super::store::{self, Filter};
use crate::api::{Body, Q, stream_key};
use crate::model::Owner;
use crate::{Caller, Code, Error, Result, hash_token};
use agent_proto::{CommandRequest, ErrorCode, LoginPoll, Mirrored, Reply, State as Snapshot, StreamEvent};
use axum::Extension;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

type S = State<Arc<Code>>;

/// Largest frame a daemon may send (an entities batch, a diff reply).
pub const MAX_FRAME: usize = 16 << 20;
/// Threads one client may ask detail for.
const MAX_THREADS: usize = 200;
/// How long after one that failed an open event stream reads the table again.
const CATCH_UP_AGAIN: Duration = Duration::from_secs(1);
/// How long an open event stream goes on before it asks again who reads it.
pub(super) const ASK_AGAIN: Duration = Duration::from_secs(10);

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/login", post(login))
        .route("/v1/code/agents/login/poll", post(poll))
        .route("/v1/code/agents/connect", get(connect).delete(disconnect))
        .route("/v1/code/agents/shares/{id}", get(share::public))
        .route("/v1/code/agents/{owner}/install-codes", post(install_code))
        .route("/v1/code/agents/{owner}/login/approve", post(approve))
        .route("/v1/code/agents/{owner}/login/deny", post(deny))
        .route("/v1/code/agents/{owner}/login/{user_code}", get(pending_login))
        .route("/v1/code/agents/{owner}/machines", get(list_machines).post(add_machine))
        .route("/v1/code/agents/{owner}/machines/{machine}", patch(update_machine).delete(revoke_machine))
        .route("/v1/code/agents/{owner}/machines/{machine}/commands", post(command))
        .route("/v1/code/agents/{owner}/machines/{machine}/projects", post(create_project))
        .route("/v1/code/agents/{owner}/threads/{thread}/work", post(take_work).delete(drop_work))
        .route("/v1/code/agents/{owner}/state", get(state))
        .route("/v1/code/agents/{owner}/events", get(events))
        .route("/v1/code/agents/{owner}/canvas", get(super::docs::get_canvas).put(super::docs::put_canvas))
        .route("/v1/code/agents/{owner}/settings", get(super::docs::get_settings).put(super::docs::put_settings))
        .route("/v1/code/agents/{owner}/endpoints", get(super::endpoints::list_profiles))
        .route("/v1/code/agents/{owner}/endpoints/{id}", put(super::endpoints::put_profile).delete(super::endpoints::delete_profile))
        .route("/v1/code/agents/{owner}/gateway", get(super::gateway::get_plan).put(super::gateway::put_plan).delete(super::gateway::delete_plan))
        .route("/v1/code/agents/{owner}/gateway/members", post(super::gateway::join))
        .route("/v1/code/agents/{owner}/gateway/members/{machine}", delete(super::gateway::leave))
        .route("/v1/code/agents/{owner}/gateway/move", post(super::gateway::move_gateway))
        .route("/v1/code/agents/{owner}/gateway/public", put(super::gateway::set_public))
        .route("/v1/code/agents/{owner}/gateway/keys", post(super::gateway::new_key))
        .route("/v1/code/agents/{owner}/gateway/keys/{client}", delete(super::gateway::revoke_key))
        .route("/v1/code/agents/{owner}/gateway/links", get(super::gateway_links::list).post(super::gateway_links::create))
        .route("/v1/code/agents/{owner}/gateway/links/{id}", delete(super::gateway_links::revoke))
        .route("/v1/code/agents/{owner}/gateway/links/claim", post(super::gateway_links::claim))
        .route("/v1/code/agents/{owner}/gateway/shares", get(super::gateway_share::list))
        .route("/v1/code/agents/{owner}/gateway/shares/{org}", put(super::gateway_share::put).delete(super::gateway_share::delete))
        .route("/v1/code/agents/{owner}/gateway/shared", get(super::gateway_share::shared).delete(super::gateway_share::leave))
        .route("/v1/code/agents/{owner}/gateway/me", get(super::gateway_me::get_me))
        .route("/v1/code/agents/{owner}/gateway/signins", post(super::gateway_me::signin_start))
        .route("/v1/code/agents/{owner}/gateway/signins/{id}", get(super::gateway_me::signin_status).delete(super::gateway_me::signin_cancel))
        .route("/v1/code/agents/{owner}/gateway/signins/{id}/finish", post(super::gateway_me::signin_finish))
        .route("/v1/code/agents/{owner}/gateway/accounts/{account}", patch(super::gateway_me::account_set).delete(super::gateway_me::account_remove))
        .route("/v1/code/agents/{owner}/threads/{thread}/shares", post(share::create))
        .route("/v1/code/agents/{owner}/shares", get(share::list))
        .route("/v1/code/agents/{owner}/shares/{id}", delete(share::revoke))
        .merge(super::sandbox::api::routes())
        .merge(super::automations::api::routes())
        .merge(super::linear::api::routes())
        .merge(super::lookup::routes())
}

// ── who may do what ──

/// Reading an owner's agents (machines, state, events): the owner's tokens, agents included.
/// Everyone else gets a 404, so they don't learn what's there.
pub(super) fn readable(code: &Code, caller: &Caller, owner: &str) -> Result<Owner> {
    let o = code.owner_or_404(owner)?;
    if !Code::acts_for(caller, &o.id) {
        return Err(Error::NotFound(format!("owner {owner}")));
    }
    Ok(o)
}

/// Driving an owner's agents (commands): the owner's tokens, agents included. What an agent's
/// command may do is narrowed by `policy::agent_may`.
fn drivable(code: &Code, caller: &Caller, owner: &str) -> Result<Owner> {
    let o = code.owner_or_404(owner)?;
    match caller {
        _ if Code::acts_for(caller, &o.id) => Ok(o),
        Caller::Anonymous => Err(Error::Unauthorized),
        _ => Err(Error::Forbidden(format!("not allowed to drive {owner}'s agents"))),
    }
}

/// Adding, renaming and revoking machines: the owner, not its agents.
pub(crate) fn manageable(code: &Code, caller: &Caller, owner: &str) -> Result<Owner> {
    let o = code.owner_or_404(owner)?;
    match caller {
        _ if Code::manages(caller, &o.id) => Ok(o),
        Caller::Anonymous => Err(Error::Unauthorized),
        c if c.agent().is_some() => Err(Error::Forbidden(format!("agent tokens can't manage {owner}'s machines"))),
        _ => Err(Error::Forbidden(format!("not allowed to manage {owner}'s machines"))),
    }
}

/// A machine name: trimmed, one line, at most 64 characters.
pub(crate) fn machine_name(v: Option<&Value>, default: &str) -> Result<String> {
    let name = match v {
        None | Some(Value::Null) => default.to_string(),
        Some(Value::String(s)) => s.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(64).collect(),
        Some(_) => return Err(Error::Invalid("name must be a string".into())),
    };
    if name.is_empty() {
        return Err(Error::Invalid("name can't be empty".into()));
    }
    Ok(name)
}

/// A `PATCH …/machines/{machine}` body: each key that is there changes that field.
pub(crate) fn machine_patch(b: &Value) -> Result<store::MachinePatch> {
    const KEYS: [&str; 6] = ["name", "color", "kind", "role", "tags", "temporary"];
    let o = b.as_object().ok_or_else(|| Error::Invalid("the body is an object".into()))?;
    if !KEYS.iter().any(|k| o.contains_key(*k)) {
        return Err(Error::Invalid("say what to change: name, color, kind, role, tags or temporary".into()));
    }
    fn field<T: serde::de::DeserializeOwned>(o: &serde_json::Map<String, Value>, k: &str) -> Result<Option<Option<T>>> {
        o.get(k)
            .map(|v| serde_json::from_value(v.clone()).map_err(|_| Error::Invalid(format!("{k} {v} isn't one roll knows"))))
            .transpose()
    }
    let role = match o.get("role") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(r)) => Some(Some(agent_proto::MachineRole::parse(r).map_err(Error::Invalid)?)),
        Some(_) => return Err(Error::Invalid("role is a string".into())),
    };
    let tags = match o.get("tags") {
        None => None,
        Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(a)) => {
            let tags = a.iter().map(|t| t.as_str().map(str::to_string).ok_or_else(|| Error::Invalid("tags are strings".into()))).collect::<Result<Vec<_>>>()?;
            Some(agent_proto::MachineAppearance::check_tags(tags).map_err(Error::Invalid)?)
        }
        Some(_) => return Err(Error::Invalid("tags is a list of strings".into())),
    };
    // `temporary`: a lifetime ({"idle_minutes": N}, {"idle_hours": N} or {"at": ms}), or null (Keep).
    let lifetime = match o.get("temporary") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => {
            let l: agent_proto::MachineLifetime =
                serde_json::from_value(v.clone()).map_err(|_| Error::Invalid("temporary is {\"idle_minutes\": N}, {\"idle_hours\": N} or {\"at\": <unix ms>}, or null to keep it".into()))?;
            let l = l.check().map_err(Error::Invalid)?;
            if let agent_proto::MachineLifetime::At(at) = l
                && at <= code_sql::now_ms().max(0) as u64
            {
                return Err(Error::Invalid("temporary.at is in the past".into()));
            }
            Some(Some(l))
        }
    };
    Ok(store::MachinePatch {
        name: o.get("name").map(|v| machine_name(Some(v).filter(|v| !v.is_null()), "")).transpose()?,
        color: field(o, "color")?,
        kind: field(o, "kind")?,
        role,
        tags,
        lifetime,
    })
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    roll_crypto::random(&mut b);
    hex::encode(b)
}

/// A machine token: `rlm_` and 48 hex characters.
pub(crate) fn new_machine_token() -> String {
    format!("rlm_{}", random_hex(24))
}

/// `XXXX-XXXX` from letters that can't spell words or be confused with each other.
fn new_user_code() -> String {
    const ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";
    let mut b = [0u8; 8];
    roll_crypto::random(&mut b);
    let s: String = b.iter().map(|x| ALPHABET[(*x as usize) % ALPHABET.len()] as char).collect();
    format!("{}-{}", &s[..4], &s[4..])
}

/// A user code as typed: any case, with or without the dash.
fn normalize_user_code(s: &str) -> String {
    let s: String = s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    if s.len() == 8 { format!("{}-{}", &s[..4], &s[4..]) } else { s }
}

// ── device login ──

/// An optional one-line field of what a machine says about itself (at most 64 characters).
fn machine_detail(v: Option<&Value>, what: &str) -> Result<Option<String>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => Ok(machine_name(v, "").ok()),
        Some(_) => Err(Error::Invalid(format!("{what} must be a string"))),
    }
}

/// Who started a login, for its per-client cap: the client's address as event streams count it
/// (`X-Forwarded-For` only when the operator trusts the proxy; another node's verified client in
/// a cluster), with an IPv6 address's /64 standing for it (one host often has a whole /64).
fn login_client(code: &Code, parts: &Parts) -> String {
    let key = crate::api::stream_key(code, &Caller::Anonymous, parts);
    match key.strip_prefix("ip:").and_then(|ip| ip.parse::<std::net::IpAddr>().ok()) {
        Some(std::net::IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            format!("ip:{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        Some(std::net::IpAddr::V6(v6)) => format!("ip:{}", v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string())),
        _ => key,
    }
}

async fn login(State(code): S, parts: Parts, Body(b): Body) -> Result<Response> {
    let name = machine_name(b.get("name"), "machine")?;
    let hostname = machine_detail(b.get("hostname"), "hostname")?;
    let os = machine_detail(b.get("os"), "os")?;
    let m = store::LoginMachine { name: &name, hostname: hostname.as_deref(), os: os.as_deref() };
    let client = login_client(&code, &parts);
    for _ in 0..8 {
        let device_code = format!("rld_{}", random_hex(32));
        let user_code = new_user_code();
        match store::create_login(code.db.sql(), &hash_token(&device_code), &user_code, &m, &client, store::LOGIN_CAPS)? {
            store::NewLogin::Created => return Ok(Json(store::login_response(device_code, user_code, &code.config.web_url)).into_response()),
            store::NewLogin::CodeTaken => continue,
            store::NewLogin::Busy => {
                let msg = format!("{} logins from this address are waiting for approval; finish or let one expire first", store::MAX_PENDING_PER_CLIENT);
                return Ok(*crate::streams::too_many(&msg));
            }
        }
    }
    Err(Error::Unavailable("couldn't pick a free login code; try again".into()))
}

/// `POST …/login/poll`: a device login's poll, or an install code's one exchange (the code as
/// `device_code`, with the `name` the machine calls itself).
async fn poll(State(code): S, Body(b): Body) -> Result<Json<LoginPoll>> {
    let device_code = b.get("device_code").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| Error::Invalid("device_code is required".into()))?;
    let name = machine_name(b.get("name"), "machine")?;
    let minted = new_machine_token();
    let machine_id = crate::new_id("mch");
    let (mut poll, added) = store::poll_login(code.db.sql(), &hash_token(device_code), &machine_id, &hash_token(&minted), &name)?;
    if let LoginPoll::Approved { token: t, .. } = &mut poll {
        *t = minted;
    }
    if let Some(m) = added {
        let hub = code.agents.hub(&m.owner_id);
        let _order = hub.order.lock().await;
        code.publish_machine(&m);
    }
    Ok(Json(poll))
}

/// An install code: `rli_` and 32 hex characters.
fn new_install_code() -> String {
    format!("rli_{}", random_hex(16))
}

/// `POST …/install-codes`: "Connect your computer" in the dashboard. A one-use code for the
/// command it shows (`install.sh … rli_…`), good for [`store::LOGIN_TTL_S`]: a device login made
/// already approved, which the machine exchanges once (`POST login/poll`) for its machine token.
/// Its machine's id is chosen now, so the dashboard can watch for that machine. The code is the
/// only thing shell history and `ps` see, never the long-lived `rlm_` token.
async fn install_code(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<(StatusCode, Json<Value>)> {
    let o = manageable(&code, &caller, &owner)?;
    let machine = crate::new_id("mch");
    for _ in 0..8 {
        let install = new_install_code();
        if store::create_install_code(code.db.sql(), &hash_token(&install), &new_user_code(), &o.id, &machine)? {
            let expires_at = code_sql::now_ms() + store::LOGIN_TTL_S * 1000;
            return Ok((StatusCode::CREATED, Json(json!({ "code": install, "machine": machine, "expires_at": expires_at, "expires_in": store::LOGIN_TTL_S }))));
        }
    }
    Err(Error::Unavailable("couldn't pick a free code; try again".into()))
}

/// `GET …/login/{user_code}`: which machine a pending login is, before approving it.
async fn pending_login(State(code): S, caller: Caller, Path((owner, user_code)): Path<(String, String)>) -> Result<Json<agent_proto::PendingLogin>> {
    manageable(&code, &caller, &owner)?;
    let user_code = normalize_user_code(&user_code);
    store::pending_login(code.db.sql(), &user_code)?.map(Json).ok_or_else(|| Error::NotFound(format!("login {user_code} (it may have expired)")))
}

async fn approve(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<StatusCode> {
    decide(&code, &caller, &owner, &b, true)
}

async fn deny(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<StatusCode> {
    decide(&code, &caller, &owner, &b, false)
}

fn decide(code: &Code, caller: &Caller, owner: &str, b: &Value, approve: bool) -> Result<StatusCode> {
    let o = manageable(code, caller, owner)?;
    let user_code = b.get("user_code").and_then(Value::as_str).map(normalize_user_code).filter(|s| !s.is_empty()).ok_or_else(|| Error::Invalid("user_code is required".into()))?;
    let name = match b.get("name") {
        None | Some(Value::Null) => None,
        v => Some(machine_name(v, "machine")?),
    };
    if !store::decide_login(code.db.sql(), &user_code, &o.id, approve, name.as_deref())? {
        return Err(Error::NotFound(format!("login {user_code} (it may have expired)")));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ── machines ──

async fn list_machines(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Vec<agent_proto::Machine>>> {
    let o = readable(&code, &caller, &owner)?;
    Ok(Json(store::machines(code.db.sql(), &o.id)?.iter().map(|m| code.machine_json(m)).collect()))
}

/// "Add machine" in the dashboard: a machine and its token, at once (sandboxes and scripts).
async fn add_machine(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let o = manageable(&code, &caller, &owner)?;
    let name = machine_name(b.get("name"), "machine")?;
    let minted = new_machine_token();
    let hub = code.agents.hub(&o.id);
    let _order = hub.order.lock().await;
    match store::add_machine(code.db.sql(), &crate::new_id("mch"), &o.id, &name, &hash_token(&minted))? {
        Some(m) => {
            code.publish_machine(&m);
            Ok((StatusCode::CREATED, Json(json!({ "machine": code.machine_json(&m), "token": minted }))))
        }
        None => Err(Error::Unprocessable(format!("{owner} has {} machines; remove one first", store::MAX_MACHINES))),
    }
}

/// Rename a machine, or change its colour, kind, role, tags or lifetime: `{name?, color?, kind?,
/// role?, tags?, temporary?}`, at least one; `null` clears one (a colour or kind back to the one
/// made from its id and OS; `temporary: null` is Keep). A lifetime set starts its clock now.
async fn update_machine(State(code): S, caller: Caller, Path((owner, machine)): Path<(String, String)>, Body(b): Body) -> Result<Json<agent_proto::Machine>> {
    let o = manageable(&code, &caller, &owner)?;
    let patch = machine_patch(&b)?;
    if let Some(Some(l)) = patch.lifetime {
        // roll sees when a sandbox is idle, never a person's own machine.
        if matches!(l, agent_proto::MachineLifetime::IdleMinutes(_)) && store::machine(code.db.sql(), &machine)?.is_some_and(|m| m.owner_id == o.id && m.sandbox.is_none()) {
            return Err(Error::Invalid("only a sandbox can go after idle minutes; give your own machine idle_hours".into()));
        }
        code.agents.touch(&machine);
    }
    let hub = code.agents.hub(&o.id);
    let _order = hub.order.lock().await;
    let m = match store::update_machine(code.db.sql(), &o.id, &machine, &patch)? {
        store::Updated::Machine(m) => m,
        store::Updated::NotFound => return Err(Error::NotFound(format!("machine {machine}"))),
        store::Updated::Expiring => return Err(Error::Conflict(format!("{machine}'s lifetime ended and it's being removed"))),
    };
    code.publish_machine(&m);
    if m.temporary.is_some() {
        code.start_machine_expiry();
    }
    Ok(Json(code.machine_json(&m)))
}

/// A command for a temporary machine starts its idle clock again.
pub(crate) async fn used(code: &Code, m: &store::MachineRow) {
    if m.temporary.is_none() {
        return;
    }
    let hub = code.agents.hub(&m.owner_id);
    let _order = hub.order.lock().await;
    match store::used(code.db.sql(), &m.id) {
        Ok(Some(row)) => code.publish_machine(&row),
        Ok(None) => {}
        Err(e) => tracing::warn!(machine = %m.id, error = %e, "noting a temporary machine's use"),
    }
}

/// Revoke a machine: its token stops working and its link closes now.
async fn revoke_machine(State(code): S, caller: Caller, Path((owner, machine)): Path<(String, String)>) -> Result<StatusCode> {
    let o = manageable(&code, &caller, &owner)?;
    if !revoke(&code, &o.id, &machine).await? {
        return Err(Error::NotFound(format!("machine {machine}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Revoke a live machine of an owner; false if there's none.
pub(crate) async fn revoke(code: &Code, owner_id: &str, machine: &str) -> Result<bool> {
    let hub = code.agents.hub(owner_id);
    let _order = hub.order.lock().await;
    let Some(cursor) = store::revoke_machine(code.db.sql(), owner_id, machine)? else { return Ok(false) };
    code.agents.kick(machine);
    let _ = hub.events.send(Arc::new(StreamEvent::MachineRemoved { cursor, machine: agent_proto::MachineId(machine.into()) }));
    // A sandbox's machine takes the sandbox with it.
    code.kick_sandboxes(owner_id);
    Ok(true)
}

// ── the daemon's link ──

/// The live machine whose token (`rlm_…`) the request carries, looked up every time.
fn machine_of(code: &Code, headers: &axum::http::HeaderMap) -> Result<store::MachineRow> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim());
    let machine = match bearer {
        Some(t) if t.starts_with("rlm_") => store::machine_by_token(code.db.sql(), &hash_token(t))?,
        _ => None,
    };
    machine.ok_or(Error::Unauthorized)
}

/// `GET /v1/code/agents/connect`: a daemon's WebSocket. Only a machine token opens it. Without
/// an upgrade it says which machine the token is (`roll agent login --machine-token`).
async fn connect(
    State(code): S,
    headers: axum::http::HeaderMap,
    ws: std::result::Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Result<Response> {
    let machine = machine_of(&code, &headers)?;
    let Ok(ws) = ws else {
        let owner = store::owner_name(code.db.sql(), &machine.owner_id)?.ok_or_else(|| Error::NotFound("the machine's owner".into()))?;
        return Ok(Json(agent_proto::MachineLogin { machine: code.machine_json(&machine), owner }).into_response());
    };
    super::code::follow(&code);
    Ok(ws.max_message_size(MAX_FRAME).max_frame_size(MAX_FRAME).on_upgrade(move |socket| super::link::serve(code, machine, socket)).into_response())
}

/// `DELETE /v1/code/agents/connect`: a machine revokes itself (`roll agent logout`).
async fn disconnect(State(code): S, headers: axum::http::HeaderMap) -> Result<StatusCode> {
    let machine = machine_of(&code, &headers)?;
    revoke(&code, &machine.owner_id, &machine.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── state and events ──

#[derive(Deserialize)]
struct ThreadsQuery {
    threads: Option<String>,
    /// Stream what changed after this cursor (the snapshot's), like `Last-Event-ID`.
    after: Option<u64>,
}

fn filter(caller: &Caller, threads: Option<&str>) -> Result<Filter> {
    let threads: Vec<String> = threads.unwrap_or("").split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect();
    if threads.len() > MAX_THREADS {
        return Err(Error::Invalid(format!("at most {MAX_THREADS} threads")));
    }
    Ok(Filter { threads, viewer: viewer(caller) })
}

/// Who reads an owner's agents, for the threads private to one person (a bot's chat and the
/// agents it starts, docs/code/bots.md, "Agents a bot starts"): the operator sees them all; a
/// person, only their own; any other token (an org's, a bot's), none.
pub(crate) fn viewer(caller: &Caller) -> Option<String> {
    match caller {
        Caller::Admin => None,
        Caller::Owner { id, bot: None, .. } => Some(id.clone()),
        _ => Some(String::new()),
    }
}

/// Whether `caller` sees what's private to `to` (everyone, when it's nobody's alone).
pub(super) fn sees(caller: &Caller, to: Option<&str>) -> bool {
    Filter { threads: Vec::new(), viewer: viewer(caller) }.sees(to)
}

/// The thread a command to `machine` acts on: its `thread`, the one its terminal was opened in, or
/// the thread of the request it answers.
fn thread_named(code: &Code, owner_id: &str, machine: &str, command: &agent_proto::Command) -> Result<Option<String>> {
    use agent_proto::EntityKind;
    let v = serde_json::to_value(command).unwrap_or_default();
    let named = |field: &str| v.get(field).and_then(serde_json::Value::as_str);
    if let Some(t) = named("thread") {
        return Ok(Some(t.to_string()));
    }
    for (field, kind) in [("terminal", EntityKind::Terminal), ("request", EntityKind::Request)] {
        if let Some(id) = named(field) {
            return Ok(store::thread_with(code.db.sql(), owner_id, machine, kind, id)?.flatten());
        }
    }
    Ok(None)
}

/// Refuses a person's command, share or claim on a thread private to someone else, as if it
/// weren't there. `machine`: the one it's on, where the route says.
pub(crate) fn not_private(code: &Code, caller: &Caller, owner_id: &str, machine: Option<&str>, thread: &str) -> Result<()> {
    // One roll has no record of is the daemon's to refuse.
    if reads(code, caller, owner_id, What::Thread(machine, thread))?.unwrap_or(true) { Ok(()) } else { Err(Error::NotFound(format!("thread {thread}"))) }
}

async fn state(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<ThreadsQuery>) -> Result<Json<Snapshot>> {
    let o = readable(&code, &caller, &owner)?;
    let filter = filter(&caller, q.threads.as_deref())?;
    // Published changes as they are now, before the snapshot takes their threads.
    super::code::follow(&code);
    super::code::follow_owner(&code, &o.id).await;
    // The cursor first: anything newer that the snapshot also caught comes again on the stream,
    // which is harmless (upserts).
    let cursor = store::owner_cursor(code.db.sql(), &o.id)?;
    let machines = store::machines(code.db.sql(), &o.id)?.iter().map(|m| code.machine_json(m)).collect();
    let entities = store::snapshot(code.db.sql(), &o.id, &filter)?;
    Ok(Json(Snapshot { cursor, machines, entities }))
}

/// Where a stream is.
struct Stream {
    code: Arc<Code>,
    owner_id: String,
    filter: Filter,
    rx: broadcast::Receiver<Arc<StreamEvent>>,
    /// The newest cursor sent (or skipped as already known).
    high: u64,
    /// Read the table after `high` before going on live.
    catch_up: bool,
    backlog: VecDeque<StreamEvent>,
    /// Who opened it, and who they are as last asked ([`Agents::ask_again`](super::Agents)).
    opener: crate::api::Opener,
    caller: Caller,
    asked: tokio::time::Instant,
    /// Opened in a signed-in session. Only the stream's person in their own gets their profile
    /// (docs/code/bots.md §7.9), never a token that acts for them (an agent's, a bot's).
    session: bool,
    /// They don't read it now, or nobody can say: nothing goes out.
    held: bool,
    /// What [`reads`] answered since then, by what it was asked about.
    known: HashMap<String, bool>,
    _permit: crate::streams::Permit,
}

fn cursor_of(ev: &StreamEvent) -> Option<u64> {
    match ev {
        StreamEvent::Entity(m) => Some(m.cursor),
        StreamEvent::Machine { cursor, .. }
        | StreamEvent::MachineRemoved { cursor, .. }
        | StreamEvent::Canvas { cursor, .. }
        | StreamEvent::Settings { cursor, .. }
        | StreamEvent::Automation { cursor, .. }
        | StreamEvent::AutomationRemoved { cursor, .. }
        | StreamEvent::AutomationRun { cursor, .. } => Some(*cursor),
        StreamEvent::Delta { .. } | StreamEvent::Usage { .. } | StreamEvent::Notice { .. } | StreamEvent::BotSession { .. } | StreamEvent::Bot { .. } | StreamEvent::BotRequest { .. } | StreamEvent::BotRoutine { .. } | StreamEvent::Profile { .. } => None,
    }
}

fn kind_of(ev: &StreamEvent) -> &'static str {
    match ev {
        StreamEvent::Entity(_) => "entity",
        StreamEvent::Machine { .. } => "machine",
        StreamEvent::MachineRemoved { .. } => "machine_removed",
        StreamEvent::Delta { .. } => "delta",
        StreamEvent::Usage { .. } => "usage",
        StreamEvent::Canvas { .. } => "canvas",
        StreamEvent::Settings { .. } => "settings",
        StreamEvent::Automation { .. } => "automation",
        StreamEvent::AutomationRemoved { .. } => "automation_removed",
        StreamEvent::AutomationRun { .. } => "automation_run",
        StreamEvent::Notice { .. } => "notice",
        StreamEvent::BotSession { .. } => "bot_session",
        StreamEvent::Bot { .. } => "bot",
        StreamEvent::BotRequest { .. } => "bot_request",
        StreamEvent::BotRoutine { .. } => "bot_routine",
        StreamEvent::Profile { .. } => "profile",
    }
}

impl Stream {
    /// Ask again who opened the stream, and go on as who they are now. Nothing more goes out once
    /// they don't read the owner's agents (left the org, no longer an admin, a bot's token whose turn
    /// ended), or while roll can't tell. Whether the stream ends isn't decided here: that's
    /// `roll_auth::stay`'s, for every stream.
    fn ask_who(&mut self) {
        self.known.clear();
        self.asked = tokio::time::Instant::now();
        self.held = match self.opener.caller(&self.code) {
            Ok(c) if Code::acts_for(&c, &self.owner_id) => {
                self.filter.viewer = viewer(&c);
                self.caller = c;
                false
            }
            Ok(_) => true,
            Err(e) => {
                tracing::debug!(error = %e, "agents event stream: asking again who reads it");
                true
            }
        };
    }

    /// Whether the reader reads this ([`reads`]); something roll has no record of, they don't.
    fn reads(&mut self, what: What<'_>) -> bool {
        // The operator reads all of it.
        if matches!(self.caller, Caller::Admin) {
            return true;
        }
        let key = format!("{what:?}");
        if let Some(known) = self.known.get(&key) {
            return *known;
        }
        match reads(&self.code, &self.caller, &self.owner_id, what) {
            Ok(Some(yes)) => {
                self.known.insert(key, yes);
                yes
            }
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(error = %e, "agents event stream: who reads this");
                false
            }
        }
    }

    /// A thread's record goes by before the next word written in it: when it says something else
    /// about whose it is than what's known, that's asked again, as are the terminals once it's
    /// somebody else's (one may be open in it).
    fn heed(&mut self, ev: &StreamEvent) {
        let StreamEvent::Entity(m) = ev else { return };
        let agent_proto::Entity::Thread(t) = &m.entity else { return };
        let sees = self.filter.sees(m.private_to.as_deref());
        let thread = format!("{:?}", What::Thread(Some(&m.machine.0), t.id.as_str()));
        if self.known.get(&thread).is_some_and(|known| *known != sees) {
            self.known.remove(&thread);
        }
        if !sees {
            self.known.retain(|what, _| !what.starts_with("Terminal("));
        }
    }

    /// The event as the reader gets it, if they do.
    fn given(&mut self, ev: &StreamEvent) -> Option<StreamEvent> {
        // A person's stream has the bots they talk to with what was said last: theirs alone.
        if let StreamEvent::Bot { bot } = ev
            && bot.get("chat").is_some()
        {
            let id = bot["id"].as_str().unwrap_or_default();
            if !self.reads(What::Bot(id)) {
                return None;
            }
            let mut bot = bot.clone();
            if !self.reads(What::Chat(id))
                && let Some(b) = bot.as_object_mut()
            {
                b.remove("chat");
            }
            return Some(StreamEvent::Bot { bot });
        }
        // Its maker's stream has a routine whole, whichever owner's bot it's of.
        if let StreamEvent::BotRoutine { routine } = ev
            && routine["deleted"] != true
        {
            let id = routine["id"].as_str().unwrap_or_default();
            if !self.reads(What::Bot(routine["bot"].as_str().unwrap_or_default())) {
                return None;
            }
            if !self.reads(What::Waiting(id)) {
                let routine = Box::new(crate::bots::schedules::without_waiting(&self.code, id)?);
                return Some(StreamEvent::BotRoutine { routine });
            }
        }
        self.wants(ev).then(|| ev.clone())
    }

    fn wants(&mut self, ev: &StreamEvent) -> bool {
        match ev {
            StreamEvent::Entity(m) => self.filter.wants(m),
            StreamEvent::Machine { .. }
            | StreamEvent::MachineRemoved { .. }
            | StreamEvent::Canvas { .. }
            | StreamEvent::Settings { .. }
            | StreamEvent::Automation { .. }
            | StreamEvent::AutomationRemoved { .. }
            | StreamEvent::AutomationRun { .. }
            | StreamEvent::Usage { .. }
            | StreamEvent::Notice { .. }
            | StreamEvent::Bot { .. }
            | StreamEvent::BotRoutine { .. } => true,
            StreamEvent::BotSession { session } => self.reads(What::Session(session["id"].as_str().unwrap_or_default())),
            StreamEvent::BotRequest { item } => self.reads(What::Session(item["request"]["session"].as_str().unwrap_or_default())),
            StreamEvent::Profile { .. } => {
                self.session && self.caller.agent().is_none() && matches!(&self.caller, Caller::Owner { id, bot: None, .. } if *id == self.owner_id)
            }
            StreamEvent::Delta { machine, delta } => match delta {
                agent_proto::Delta::Text { thread, .. } | agent_proto::Delta::Output { thread, .. } => {
                    self.filter.threads.iter().any(|t| t == thread.as_str()) && self.reads(What::Thread(Some(&machine.0), thread.as_str()))
                }
                agent_proto::Delta::Terminal { terminal, .. } => self.reads(What::Terminal(&machine.0, terminal.as_str())),
            },
        }
    }

    /// One page of what changed after `high`, from the table, into the backlog.
    fn read_page(&mut self) -> Result<()> {
        let db = self.code.db.sql();
        let (entities, more_entities) = store::entities_after(db, &self.owner_id, self.high, &self.filter)?;
        let machines = store::machines_after(db, &self.owner_id, self.high)?;
        let more_machines = machines.len() as i64 == store::PAGE;
        let mut evs: Vec<StreamEvent> = entities.into_iter().map(|m: Mirrored| StreamEvent::Entity(Box::new(m))).collect();
        for m in &machines {
            evs.push(if m.revoked {
                StreamEvent::MachineRemoved { cursor: m.cursor, machine: agent_proto::MachineId(m.id.clone()) }
            } else {
                StreamEvent::Machine { cursor: m.cursor, machine: Box::new(self.code.machine_json(m)) }
            });
        }
        // One row per owner and document: its last save, if it's newer.
        for kind in super::docs::Doc::ALL {
            if let Some(d) = super::docs::after(db, kind, &self.owner_id, self.high)? {
                evs.push(d.event(kind));
            }
        }
        // Automations and their runs (docs/code/automations.md).
        let automations = super::automations::defs::after(db, &self.owner_id, self.high, store::PAGE)?;
        let more_automations = (automations.len() as i64 == store::PAGE).then(|| automations.last().map_or(0, |a| a.cursor));
        for a in &automations {
            evs.push(match a.deleted_at {
                Some(_) => StreamEvent::AutomationRemoved { cursor: a.cursor, automation: agent_proto::AutomationId(a.id.clone()) },
                None => StreamEvent::Automation { cursor: a.cursor, automation: Box::new(super::automations::defs::view(&self.code, a)) },
            });
        }
        let runs = super::automations::engine::runs_after(db, &self.owner_id, self.high, store::PAGE)?;
        let more_runs = (runs.len() as i64 == store::PAGE).then(|| runs.last().map_or(0, |r| r.cursor));
        evs.extend(runs.into_iter().map(|r| StreamEvent::AutomationRun { cursor: r.cursor, run: Box::new(r) }));
        evs.sort_by_key(|e| cursor_of(e).unwrap_or(0));
        // A full page ends where its last row is; the other tables' rows past it come next time.
        let limit = [more_entities, more_machines.then(|| machines.last().map_or(0, |m| m.cursor)), more_automations, more_runs].into_iter().flatten().min();
        let mut high = self.high;
        for ev in evs {
            let c = cursor_of(&ev).unwrap_or(0);
            if limit.is_some_and(|l| c > l) {
                break;
            }
            high = high.max(c);
            self.backlog.push_back(ev);
        }
        if let Some(l) = limit {
            high = high.max(l);
        }
        self.high = high;
        self.catch_up = limit.is_some();
        Ok(())
    }

    async fn next(&mut self) -> Option<StreamEvent> {
        loop {
            let calm = self.code.agents.ask_again();
            // Asked sooner while nothing goes out: a database that was away for a moment is back.
            let every = |held: bool| if held { calm / 5 } else { calm };
            if self.asked.elapsed() >= every(self.held) {
                self.ask_who();
            }
            let every = every(self.held);
            if self.held {
                // What comes meanwhile waits in `rx`, and is judged as things are then.
                tokio::time::sleep_until(self.asked + every).await;
                continue;
            }
            if let Some(ev) = self.backlog.pop_front() {
                match self.given(&ev) {
                    Some(ev) => return Some(ev),
                    None => continue,
                }
            }
            if self.catch_up {
                if let Err(e) = self.read_page() {
                    tracing::warn!(error = %e, "agents event stream: catching up");
                    tokio::time::sleep(CATCH_UP_AGAIN).await;
                }
                continue;
            }
            // Quiet or not, whoever reads is asked about again in time.
            let Ok(got) = tokio::time::timeout_at(self.asked + every, self.rx.recv()).await else { continue };
            match got {
                Ok(ev) => {
                    self.heed(&ev);
                    if let Some(c) = cursor_of(&ev) {
                        if c <= self.high {
                            continue;
                        }
                        self.high = c;
                    }
                    if let Some(ev) = self.given(&ev) {
                        return Some(ev);
                    }
                }
                // Missed some: the table has every durable one (deltas are only smoothness).
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.catch_up = true;
                    self.known.clear();
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// `GET /v1/code/agents/{owner}/events`: SSE. Durable events carry their cursor as `id:`; a
/// reconnect with `Last-Event-ID` (or `?after=`) first gets everything after it from the table.
async fn events(State(code): S, caller: Caller, via: crate::api::Via, parts: Parts, Path(owner): Path<String>, Q(q): Q<ThreadsQuery>) -> Result<Response> {
    let o = readable(&code, &caller, &owner)?;
    let filter = filter(&caller, q.threads.as_deref())?;
    super::code::follow(&code);
    // Both carry "the newest cursor this client has": resume after the newer of the two (a
    // reconnecting EventSource sends a fresh Last-Event-ID with the URL it first opened). A
    // Last-Event-ID that isn't a cursor is ignored: browsers may send an empty one.
    let last = parts.headers.get("last-event-id").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    let after = last.max(q.after);
    let permit = match code.stream_permit(stream_key(&code, &caller, &parts)) {
        Ok(p) => p,
        Err(resp) => return Ok(*resp),
    };
    let rx = code.agents.hub(&o.id).events.subscribe();
    let high = match after {
        Some(a) => a,
        None => store::owner_cursor(code.db.sql(), &o.id)?,
    };
    let s = Stream {
        code: code.clone(),
        owner_id: o.id,
        filter,
        rx,
        high,
        catch_up: after.is_some(),
        backlog: VecDeque::new(),
        opener: crate::api::Opener::of(&parts),
        caller,
        asked: tokio::time::Instant::now(),
        held: false,
        session: via == crate::api::Via::Session,
        known: HashMap::new(),
        _permit: permit,
    };
    let stream = futures::stream::unfold(s, |mut s| async move {
        let ev = s.next().await?;
        let mut sse = SseEvent::default().event(kind_of(&ev)).data(serde_json::to_string(&ev).unwrap_or_default());
        if let Some(c) = cursor_of(&ev) {
            sse = sse.id(c.to_string());
        }
        Some((Ok::<_, std::convert::Infallible>(sse), s))
    });
    // Something at once: an engine that resolves `fetch` only on the first body bytes (WebKit)
    // otherwise showed "Reconnecting…" until the first record or keep-alive (up to 15 s).
    let opened = futures::stream::once(async { Ok::<_, std::convert::Infallible>(SseEvent::default().comment("open")) });
    Ok(Sse::new(futures::StreamExt::chain(opened, stream)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

// ── commands ──

/// `POST …/machines/{machine}/commands`: forward a command to the daemon and answer its reply.
/// A daemon's error, the machine being offline or not answering are `Reply::Error`s too, with
/// a status to match and `error` set. Commands that work on a roll code repo get a grant for it
/// (`code.rs`), and a published branch's change is added to the reply.
#[allow(clippy::too_many_arguments)]
async fn command(
    State(code): S,
    caller: Caller,
    fwd: super::code::Forward,
    api: Option<Extension<ApiRouter>>,
    ext: axum::http::Extensions,
    headers: axum::http::HeaderMap,
    Path((owner, machine)): Path<(String, String)>,
    Body(b): Body,
) -> Result<Response> {
    let o = drivable(&code, &caller, &owner)?;
    let m = live_machine(&code, &o, &machine)?;
    // A bot's trusted turn on its own sandbox runs its threads in full_access (docs/code/bots.md,
    // "Its own sandbox"); every other agent caller is held to auto_edit. The daemon holds a lowered
    // turn's threads at auto_edit whatever this says.
    // A bot's turn reaches this route before it's lowered for `TURN_COMMANDS` only (their replies
    // are an id or Ok): any other command lowers it first, or is held (`bots::lower`).
    let kind = b["command"]["type"].as_str().unwrap_or_default().to_string();
    let own_turn = caller.bot().and_then(|b| b.turn.clone());
    // Everything that lowers a turn runs only with full access on (`Code::full_access_enabled`):
    // off, this route is as it always was.
    let lowering = crate::bots::lower::active(&code);
    // By the caller's own turn, whatever form its token came in (a header's Bearer or Basic).
    let allowed = crate::bots::lower::TURN_COMMANDS.contains(&kind.as_str());
    if lowering
        && let Some(t) = &own_turn
        && !allowed
        && !crate::bots::lower::before_outside(&code, crate::bots::lower::Holder::Turn(t.clone())).await
    {
        return Ok(crate::bots::lower::held());
    }
    // Answered in roll's words only while its turn would wait for its lowering (never with full
    // access off: nothing changes for a turn that can't run in it).
    let screened = lowering && allowed && own_turn.as_deref().is_some_and(|t| crate::bots::lower::waits_turn(&code, t));
    // A new thread runs in full access only on a provider whose own web tools its daemon turns off.
    let web_off = b["command"]["type"] != "thread.create" || b["command"]["provider"].as_str().is_some_and(|p| agent_proto::ProviderId(p.into()).turns_web_off());
    let full_access = caller.agent().is_some() && web_off && super::policy::full_access(&code, &caller, crate::mcp::token_of(&code, &headers).as_deref(), &m)?;
    // The wire's default for a person is full_access. Give agent callers the most they may have
    // by default, while keeping explicit requests subject to the same policy below.
    let mut b = b;
    if caller.agent().is_some() && b["command"]["type"] == "thread.create" && b["command"].get("runtime_mode").is_none() {
        b["command"]["runtime_mode"] = json!(super::policy::default_runtime(full_access));
    }
    let mut req: CommandRequest = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid command: {e}")))?;
    // What roll's relay alone sets is never a caller's (`outside`: an answer from someone who read
    // outside text). With full access off, nothing lowering adds goes on: the command is as it
    // always was, and `bot.lower` is one this route doesn't know.
    match &mut req.command {
        agent_proto::Command::RequestRespond { outside, .. } => *outside = false,
        agent_proto::Command::BotLower { .. } if !lowering => return Err(Error::Invalid("invalid command: unknown variant `bot.lower`".into())),
        _ => {}
    }
    if !lowering {
        match &mut req.command {
            agent_proto::Command::ThreadCreate { bot_turn, .. }
            | agent_proto::Command::ThreadConfigure { bot_turn, .. }
            | agent_proto::Command::MessageSend { bot_turn, .. }
            | agent_proto::Command::MessageEdit { bot_turn, .. }
            | agent_proto::Command::MessagePromote { bot_turn, .. }
            | agent_proto::Command::MessageReorder { bot_turn, .. } => *bot_turn = None,
            agent_proto::Command::ThreadFork { bot_turn, runtime_mode, .. } => {
                *bot_turn = None;
                *runtime_mode = None;
            }
            agent_proto::Command::BotStart { turn, .. } => *turn = None,
            _ => {}
        }
    }
    if req.id.trim().is_empty() || req.id.len() > 128 {
        return Err(Error::Invalid("id must be 1 to 128 characters".into()));
    }
    used(&code, &m).await;
    // A thread private to someone else (a bot's chat, its agents) isn't there for this caller.
    if let Some(thread) = thread_named(&code, &o.id, &m.id, &req.command)? {
        not_private(&code, &caller, &o.id, Some(&m.id), &thread)?;
    }
    if caller.agent().is_some() {
        let current = match &req.command {
            agent_proto::Command::ThreadConfigure { thread, .. } => {
                store::thread_of(code.db.sql(), &o.id, &thread.0)?.filter(|(mid, _)| *mid == m.id).map(|(_, t)| (t.runtime_mode, t.interaction_mode))
            }
            _ => None,
        };
        super::policy::agent_may(&req.command, current, full_access).map_err(Error::Forbidden)?;
        // A daemon holds an agent's fork, message or edit to `auto_edit`, steered or queued
        // (agent_proto::feature::AGENT_CEILING); one too old to gets none of them (a bot's turn
        // brings its home up to it first: `home_update`).
        if matches!(&req.command, agent_proto::Command::ThreadFork { .. } | agent_proto::Command::MessageSend { .. } | agent_proto::Command::MessageEdit { .. })
            && !m.info.as_ref().is_some_and(|i| i.has(agent_proto::feature::AGENT_CEILING))
        {
            return Err(Error::Forbidden("the machine's daemon is too old to hold an agent's messages to auto_edit: update `roll` on it".into()));
        }
    }
    // A bot's threads run without the checkout's own settings and hooks, or not at all. The link
    // checks again on its daemon's hello; an offline machine's row says nothing of the one to come.
    let by = sender(&caller);
    let why = match code.agents.online(&m.id) {
        true => crate::bots::checkout::refused(&code, &m.id, &by, &req.command, m.info.as_ref()),
        false => crate::bots::checkout::wrong_agent(&by, &req.command),
    };
    if let Some(why) = why {
        return Err(Error::Conflict(why));
    }
    // Machine settings never carry a credential: refused here, before they reach the machine
    // (the daemon checks again).
    match &mut req.command {
        agent_proto::Command::MachineConfigure { settings } => {
            (**settings).clone().check().map_err(Error::Invalid)?;
        }
        // An endpoint's key arrives sealed to the daemon: the relay can only check its shape
        // and forwards it without keeping it (docs/code/agents.md, "Endpoints"). A `roll://` key
        // is bound to the sender here, and sent sealed from roll secrets (`endpoint_refs`).
        agent_proto::Command::EndpointSet { endpoint, key } => {
            let spec = endpoint.clone().check().map_err(Error::Invalid)?;
            if let agent_proto::KeyChange::Set { sealed } = key {
                sealed.check().map_err(Error::Invalid)?;
            }
            match spec.roll_ref() {
                Some(r) => super::endpoint_refs::bind(&code, &o, &m, &super::endpoint_refs::Slot::Endpoint(spec.id.clone()), r, &crate::SecretsAsker::of(&ext)).await?,
                None => super::endpoint_refs::unbind(&code, &m.id, &super::endpoint_refs::Slot::Endpoint(spec.id.clone()))?,
            }
        }
        agent_proto::Command::EndpointKey { .. } => return Err(Error::Forbidden("endpoint.key comes from roll's relay only".into())),
        // A bot's turn carries its token for roll code's MCP: only the bot's own dispatch sends it.
        agent_proto::Command::BotStart { .. } => return Err(Error::Forbidden("bot.start comes from roll's relay only".into())),
        agent_proto::Command::BotLower { .. } => return Err(Error::Forbidden("bot.lower comes from roll's relay only".into())),
        // The org's pool is managed only through its routes (docs/code/bots.md §8.2).
        c if c.is_pool() => return Err(Error::Forbidden("the pool's commands come from roll's relay only".into())),
        // A move seals the gateway's sign-ins to a machine's own seal key, never one a caller
        // names: only the relay's move (`gateway::move_gateway`) sends these.
        agent_proto::Command::GatewayExport { .. } | agent_proto::Command::GatewayImport { .. } => {
            return Err(Error::Forbidden("moving the gateway comes from roll's relay only: POST …/gateway/move".into()));
        }
        c if c.is_relay_only() => return Err(Error::Forbidden("forwarded ports come from roll's relay only".into())),
        agent_proto::Command::GatewayUpstreamKey { .. } => return Err(Error::Forbidden("gateway.upstream_key comes from roll's relay only".into())),
        // The gateway's settings hold no secret; an upstream's key arrives sealed to the host, and
        // a client key leaves it sealed to the machine named by `seal_key` (docs/code/gateway.md).
        // An upstream's `roll://` key is bound to the sender here (`endpoint_refs`).
        agent_proto::Command::GatewayConfigure { settings } => {
            let settings = (**settings).clone().check().map_err(Error::Invalid)?;
            super::endpoint_refs::bind_upstreams(&code, &o, &m, Some(&settings), &crate::SecretsAsker::of(&ext)).await?;
        }
        agent_proto::Command::GatewayKey { key: agent_proto::KeyChange::Set { sealed }, .. } => {
            sealed.check().map_err(Error::Invalid)?;
        }
        // A subscription's sign-in runs on the host: the pasted address arrives sealed to it, and
        // its tokens never leave it.
        agent_proto::Command::GatewaySigninFinish { sealed, .. } => {
            sealed.check().map_err(Error::Invalid)?;
        }
        // The account it makes is the asker's (docs/code/gateway.md, "Your model access"), never
        // whoever a body names.
        agent_proto::Command::GatewaySigninStart { added_by, .. } => {
            *added_by = super::gateway_me::person(&code, &caller, &owner).ok().map(|(_, p)| p.id);
        }
        // A key for the public address is the relay's to make (`POST …/gateway/keys`): it keeps
        // the key's hash, which the address checks.
        agent_proto::Command::GatewayClientIssue { public: true, .. } => return Err(Error::Forbidden("a key for the gateway's public address comes from POST …/gateway/keys".into())),
        agent_proto::Command::GatewayClientIssue { seal_key, .. } => {
            check_seal_key(seal_key)?;
        }
        _ => {}
    }
    // The turn a thread is, and a fork's most, are the relay's to say, never the caller's: a bot
    // turn's threads and forks are its (`bot.lower` reaches them), and an agent's fork runs in what
    // the agent may have at most.
    let turn = caller.bot().and_then(|b| b.turn.clone());
    // A turn's threads and words go only to a daemon that keeps them the turn's (hello's
    // `bot.lower`): an older one drops the tag, and with it every check of it.
    // Only where the turn may run in full access: an older daemon takes a turn's threads as it
    // always did otherwise. Roll's words only (the machine's name is the owner's).
    if turn.is_some()
        && full_access
        && matches!(kind.as_str(), "thread.create" | "thread.fork" | "thread.configure" | "message.send" | "message.edit" | "message.promote" | "message.reorder")
        && !m.info.as_ref().is_some_and(|i| i.has(agent_proto::feature::BOT_LOWER))
    {
        return Err(Error::Conflict("this machine runs an older roll that can't keep a bot's turn's threads apart: update roll there".into()));
    }
    let stamp = if lowering { turn.clone() } else { None };
    match &mut req.command {
        agent_proto::Command::ThreadCreate { bot_turn, .. }
        | agent_proto::Command::ThreadConfigure { bot_turn, .. }
        | agent_proto::Command::MessageSend { bot_turn, .. }
        | agent_proto::Command::MessageEdit { bot_turn, .. }
        | agent_proto::Command::MessagePromote { bot_turn, .. }
        | agent_proto::Command::MessageReorder { bot_turn, .. } => *bot_turn = stamp.clone(),
        agent_proto::Command::ThreadFork { bot_turn, runtime_mode, .. } => {
            *bot_turn = stamp.clone();
            // The caller's most, lowering turns only (off, no fork carries one, as ever).
            *runtime_mode = (lowering && caller.agent().is_some()).then(|| super::policy::default_runtime(full_access));
        }
        _ => {}
    }
    // Where a message, a setting, a fork or an answer goes: a bot turn's thread, as the relay knows
    // it (its daemon checks the turn's own tag too).
    use crate::bots::lower::Dest;
    let dest = match &req.command {
        agent_proto::Command::MessageSend { thread, .. }
        | agent_proto::Command::MessageEdit { thread, .. }
        | agent_proto::Command::MessagePromote { thread, .. }
        | agent_proto::Command::MessageReorder { thread, .. }
        | agent_proto::Command::ThreadConfigure { thread, .. }
        | agent_proto::Command::ThreadFork { thread, .. } => Some(Dest::Thread(thread.as_str())),
        agent_proto::Command::RequestRespond { request, .. } => Some(Dest::Request(request.as_str())),
        _ => None,
    };
    let has_dest = lowering && dest.is_some();
    // Words or an answer from someone who read outside text (their token's mark, or marks that
    // can't be read), whoever they are.
    let outside_words = matches!(kind.as_str(), "message.send" | "message.edit" | "message.promote" | "request.respond") && crate::mcp_flow::handed_untrusted().is_some();
    let dest_turn = match dest {
        Some(d) if lowering || outside_words => crate::bots::lower::turn_of(&code, &o.id, d)?,
        _ => None,
    };
    // Into a bot turn's thread: the turn holds it for good, whatever lowering does below.
    if outside_words
        && let Some(t) = &dest_turn
    {
        code.db.sql().write(|c| crate::bots::lower::mark(c, t))?;
    }
    // A turn's words, settings and forks go to its own threads only.
    if let Some(turn) = &turn
        && has_dest
        && dest_turn.as_ref() != Some(turn)
    {
        return Err(Error::Forbidden("a bot's turn works only in its own threads".into()));
    }
    // An answer from someone who read outside text: its daemon lowers the request's thread's turn
    // first, as it knows the thread (the mirror here may not yet).
    if lowering
        && crate::mcp_flow::handed_untrusted().is_some()
        && let agent_proto::Command::RequestRespond { outside, .. } = &mut req.command
    {
        *outside = true;
    }
    // A fork of a thread whose turn read outside text or was lowered is held to auto_edit too.
    if let (Some(dest_turn), agent_proto::Command::ThreadFork { runtime_mode, .. }) = (&dest_turn, &mut req.command)
        && !crate::bots::lower::may_raise(&code, dest_turn)?
    {
        *runtime_mode = Some(agent_proto::RuntimeMode::AutoEdit);
    }
    // Such words into a bot turn's thread: that turn's threads ask first.
    if let Some(dest_turn) = &dest_turn
        && lowering
        && outside_words
        && !crate::bots::lower::before_outside(&code, crate::bots::lower::Holder::Turn(dest_turn.clone())).await
    {
        return Ok(crate::bots::lower::held());
    }
    // A bot turn's thread is never raised past auto_edit once its turn read outside text or was
    // lowered, whoever asks (its daemon holds a lowered one too).
    if let (Some(dest_turn), agent_proto::Command::ThreadConfigure { runtime_mode: Some(agent_proto::RuntimeMode::FullAccess), .. }) = (&dest_turn, &req.command)
        && !crate::bots::lower::may_raise(&code, dest_turn)?
    {
        return Err(Error::Forbidden("this bot turn read outside text: its threads stay at auto_edit".into()));
    }
    if let (true, Some(turn)) = (full_access, &turn) {
        // Before any of its threads can run so: outside text it reads waits for `bot.lower`.
        crate::bots::lower::may_run_full(&code, turn, &m.id)?;
    }
    // What a bot's thread is given in place of the checkout's own config is the relay's to say.
    if let agent_proto::Command::ThreadCreate { project, guide, .. } = &mut req.command {
        *guide = match caller.agent() {
            Some(_) => Some(super::code::guide_for(&code, &caller, &m, project).await?),
            None => None,
        };
    }
    super::code::follow(&code);
    let granted = super::code::grant_for(&code, &caller, &m, &req.command).await?;
    let (grant, repo) = granted.map_or((None, None), |(g, r)| (Some(g), Some(r)));
    // The most an agent's command may run a turn at, on the frame for its daemon to hold it to
    // (agent_proto `RelayFrame::Command`'s `ceiling`): `full_access` only for a bot's trusted turn
    // on its own sandbox, in its own threads, while nothing has lowered it; the link checks the
    // daemon's hello again as it goes out. Any other command carries none, which a daemon reads as
    // `auto_edit` for an agent (so nothing changes on the wire while full access is off).
    let ceiling = match &turn {
        Some(t) if caller.agent().is_some() && lowering && full_access && crate::bots::lower::may_raise(&code, t)? => Some(agent_proto::RuntimeMode::FullAccess),
        _ => None,
    };
    let reply = code.machine_command_capped(&m, req.id, sender(&caller), req.command.clone(), grant, ceiling).await;
    if let Some(a) = ext.get::<crate::cluster::Answered>() {
        a.set();
    }
    // A thread a turn made or forked is the turn's, as the relay knows it too.
    if let (Some(turn), Reply::Created { id }) = (&stamp, &reply)
        && matches!(kind.as_str(), "thread.create" | "thread.fork")
    {
        crate::bots::lower::made_thread(&code, turn, id)?;
    }
    // Before its turn is lowered, a turn's command answers in roll's words only.
    let reply = if screened { crate::bots::lower::rolls_words(reply) } else { reply };
    if !matches!(reply, Reply::Error(_)) {
        match &req.command {
            agent_proto::Command::EndpointRemove { endpoint } => super::endpoint_refs::unbind(&code, &m.id, &super::endpoint_refs::Slot::Endpoint(endpoint.clone()))?,
            agent_proto::Command::GatewayRemove {} => super::endpoint_refs::bind_upstreams(&code, &o, &m, None, &crate::SecretsAsker::of(&ext)).await?,
            _ => {}
        }
    }
    let reply = match repo {
        Some(r) => super::code::published(&code, api.as_ref().map(|e| &e.0), &fwd, &m, &req.command, &r, reply).await,
        None => reply,
    };
    Ok(reply_response(reply))
}

/// A machine's seal key as `hello` says it, base64url without padding: X25519's 32 bytes, or a
/// P-256 point's 65 (roll-seal-v2-p256). Its shape only: a FIPS build refuses to seal to an X25519
/// key when it comes to sealing, saying so.
pub(super) fn check_seal_key(key: &str) -> Result<()> {
    use base64::Engine;
    let ok = matches!(key.len(), 43 | 87) && base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(key).is_ok_and(|b| matches!(b.len(), 32 | 65));
    if !ok {
        return Err(Error::Invalid("seal_key is a machine's seal key (base64url: X25519's 32 bytes, or P-256's 65)".into()));
    }
    Ok(())
}

/// Who a command is from, for the daemon: the owner's name, `agent:<name>`, or `admin`.
pub(crate) fn sender(caller: &Caller) -> String {
    match caller.agent() {
        Some(a) => format!("agent:{a}"),
        None => caller.identity().unwrap_or_else(|| "anonymous".into()),
    }
}

/// One of the owner's live machines, else a 404.
pub(super) fn live_machine(code: &Code, o: &Owner, machine: &str) -> Result<store::MachineRow> {
    match store::machine(code.db.sql(), machine)? {
        Some(m) if m.owner_id == o.id && !m.revoked => Ok(m),
        _ => Err(Error::NotFound(format!("machine {machine}"))),
    }
}

/// `POST …/machines/{machine}/projects {id, repo: {name, description?, visibility?}, path?, name?}`:
/// a new roll code repo, cloned onto the machine as a project.
async fn create_project(
    State(code): S,
    caller: Caller,
    fwd: super::code::Forward,
    api: Option<Extension<ApiRouter>>,
    Path((owner, machine)): Path<(String, String)>,
    Body(b): Body,
) -> Result<Response> {
    let o = drivable(&code, &caller, &owner)?;
    if caller.agent().is_some() {
        let add = agent_proto::Command::ProjectAdd { background: false, path: String::new(), name: None, clone: None };
        super::policy::agent_may(&add, None, false).map_err(Error::Forbidden)?;
    }
    let m = live_machine(&code, &o, &machine)?;
    let reply = super::code::create_project(&code, api.as_ref().map(|e| &e.0), &caller, &fwd, &o, &m, &b).await?;
    Ok(reply_response(reply))
}

/// `POST …/threads/{thread}/work {work? | repo, labels?, lease_s?, agent?}` → WorkItem | 204.
async fn take_work(
    State(code): S,
    caller: Caller,
    fwd: super::code::Forward,
    api: Option<Extension<ApiRouter>>,
    Path((owner, thread)): Path<(String, String)>,
    Body(b): Body,
) -> Result<Response> {
    let o = drivable(&code, &caller, &owner)?;
    not_private(&code, &caller, &o.id, None, &thread)?;
    Ok(match super::code::take_work(&code, api.as_ref().map(|e| &e.0), &caller, &fwd, &o, &thread, &b).await? {
        Some(w) => Json(w).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn drop_work(State(code): S, caller: Caller, Path((owner, thread)): Path<(String, String)>) -> Result<StatusCode> {
    let o = drivable(&code, &caller, &owner)?;
    not_private(&code, &caller, &o.id, None, &thread)?;
    super::code::drop_work(&code, &o, &thread).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn reply_status(reply: &Reply) -> StatusCode {
    match reply {
        Reply::Error(e) => match e.code {
            ErrorCode::NotFound | ErrorCode::KeyGone => StatusCode::NOT_FOUND,
            ErrorCode::Invalid => StatusCode::BAD_REQUEST,
            ErrorCode::Conflict => StatusCode::CONFLICT,
            ErrorCode::Provider => StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::MachineOffline => StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
            ErrorCode::Internal => StatusCode::BAD_GATEWAY,
        },
        _ => StatusCode::OK,
    }
}

fn reply_response(reply: Reply) -> Response {
    let status = reply_status(&reply);
    let mut body = serde_json::to_value(&reply).unwrap_or(Value::Null);
    if let Reply::Error(e) = &reply {
        body["error"] = json!(e.message);
    }
    (status, Json(body)).into_response()
}
