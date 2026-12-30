//! `/v1/code/agents/{owner}/sandboxes` (docs/code/http-api.md, "Sandboxes"): list, create, start,
//! stop, update and delete an owner's sandboxes, and what they were charged. An owner's direct
//! chat may inspect them and propose changes. Only the person can make those changes.

pub(crate) mod chat;

use super::billing::Limits;
use super::reconcile::seal_scope;
use super::store::{self, Created, NewSandbox, SandboxRow};
use super::{BackendError, BackendState, Desired, Seen, Size};
use agent_proto::MachineLifetime;
use crate::pricing::usd;
use crate::agents::api::{machine_name, new_machine_token};
use crate::agents::store::TemporaryRow;
use chat::Action;
use crate::api::{Body, Q};
use crate::{Caller, Code, Error, Result, hash_token};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

type S = State<Arc<Code>>;

/// Variables an owner may give a sandbox, and how big they may be.
const MAX_ENV: usize = 32;
const MAX_ENV_VALUE: usize = 4096;
const MAX_ENV_BYTES: usize = 32 << 10;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/sandboxes", get(list).post(create))
        .route("/v1/code/agents/{owner}/sandboxes/usage", get(usage))
        .route("/v1/code/agents/{owner}/sandboxes/{id}", delete(remove))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/start", post(start))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/stop", post(stop))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/update", post(update))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/disk", post(disk))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/ports/{port}", put(super::ports::share))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/runs", get(super::runs::list).post(super::runs::start))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/runs/{run}", get(super::runs::read))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/runs/{run}/stop", post(super::runs::stop))
        .route("/v1/code/agents/{owner}/sandboxes/{id}/files", get(super::runs::fetch).put(super::runs::send))
        .route("/v1/code/sandboxes/visit", post(super::ports::visit))
}

/// The inventory a bot in a manager's chat may inspect. Its env never leaves the server, nor
/// does where it runs (the backend) or what it costs roll: only its price.
fn sandbox_summary(code: &Code, s: &SandboxRow, temporary: Option<&TemporaryRow>, limits: &mut Limits<'_>) -> Value {
    let backend = code.sandboxes.backend.as_deref();
    let update_available = backend.is_some_and(|b| s.update_available(b));
    json!({
        "id": s.id,
        "name": s.name,
        "machine": s.machine_id,
        "size": s.size,
        "hourly": s.rates.map(|r| r.info()),
        "status": store::status_str(s.status),
        "desired": s.desired,
        "update_available": update_available,
        "image_pending": s.image_pending(),
        "image_failed": update_available && s.image_target.as_deref() == backend.and_then(|b| b.image()).as_deref(),
        "stopped_reason": s.stopped_reason(),
        "error": shown_error(s),
        "created_at": s.created_at,
        "updated_at": s.updated_at,
        "last_active_at": s.last_active_at,
        "project": s.project,
        "copy_of": s.copy_of,
        // Where its ports open in a browser (`{port}` for the port), and those anyone may open.
        "preview": code.preview_address(&s.machine_id),
        "public_ports": s.public_ports,
        // How large its disk gets by itself, and at most; null where it can't change.
        "disk_max_gb": s.disk_max_gb,
        "disk_limit_gb": s.disk_max_gb.map(|_| limits.disk_gb(s)),
        // Minutes with nothing going on after which it goes to sleep (null: it never does), and
        // when a temporary one is deleted unless it's used again (null: it's kept).
        "idle_minutes": Some(code.idle_with(s, temporary.map(|t| t.lifetime))).filter(|d| !d.is_zero()).map(|d| d.as_secs().div_ceil(60)),
        "expires_at": temporary.map(|t| match t.lifetime {
            // From the last thing that went on, not only the last command.
            MachineLifetime::IdleMinutes(_) => t.lifetime.ends(t.used_at.max(s.last_active_at.unwrap_or(0)).max(code.agents.touched(&s.machine_id).unwrap_or(0)).max(0) as u64) as i64,
            _ => t.ends(),
        }),
    })
}

/// Keep the owner's billing and secret configuration out of the inventory shared with a bot.
fn sandbox_whole(code: &Code, s: &SandboxRow, temporary: Option<&TemporaryRow>, limits: &mut Limits<'_>) -> Value {
    let mut v = sandbox_summary(code, s, temporary, limits);
    v["secrets_by"] = json!(s.secrets_by);
    v["secrets_dropped"] = json!(s.secrets_dropped);
    v["secrets_unset"] = json!(s.secrets_unset);
    v["account"] = json!(s.account);
    v["plan_limit"] = json!(s.plan_limit);
    v
}

/// One sandbox as its owner reads it.
pub(super) fn sandbox_json(code: &Code, s: &SandboxRow) -> Value {
    let m = crate::agents::store::machine(code.db.sql(), &s.machine_id).ok().flatten();
    sandbox_whole(code, s, m.and_then(|m| m.temporary).as_ref(), &mut Limits::new(code))
}

/// A sandbox's error as its owner reads it. The reconciler records only roll's own words (and a
/// plan limit's, which are roll's machines'), but a row from before it did, made on a backend
/// that isn't roll's, may name it: that one says what happened, not where.
fn shown_error(s: &SandboxRow) -> Option<String> {
    let e = s.error.as_deref()?;
    if s.plan_limit.is_none() && !["", "machines"].contains(&s.backend.as_str()) && e.to_ascii_lowercase().contains(&s.backend.to_ascii_lowercase()) {
        return Some(if s.status == agent_proto::SandboxStatus::Failed { super::FAILED.into() } else { super::TRANSIENT.into() });
    }
    Some(e.to_string())
}

/// The owner's env for a sandbox: `{NAME: "value"}`, names like `ANTHROPIC_API_KEY`. roll's own
/// variables (`ROLL_*`) are refused, as are ones that would change
/// who or where the sandbox's user is.
fn parse_env(v: Option<&Value>) -> Result<BTreeMap<String, String>> {
    let obj = match v {
        None | Some(Value::Null) => return Ok(BTreeMap::new()),
        Some(Value::Object(o)) => o,
        Some(_) => return Err(Error::Invalid("env is an object of NAME: \"value\"".into())),
    };
    if obj.len() > MAX_ENV {
        return Err(Error::Invalid(format!("env has at most {MAX_ENV} variables")));
    }
    let mut out = BTreeMap::new();
    let mut total = 0;
    for (k, v) in obj {
        let well_formed = k.len() <= 128 && k.starts_with(|c: char| c.is_ascii_uppercase()) && k.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !well_formed {
            return Err(Error::Invalid(format!("env name {k:?}: uppercase letters, digits and _, starting with a letter")));
        }
        if k.starts_with("ROLL_") || ["HOME", "USER", "PATH", "SHELL", "IS_SANDBOX"].contains(&k.as_str()) {
            return Err(Error::Invalid(format!("env name {k} is reserved")));
        }
        // The sandbox's entrypoint starts as root: nothing that makes a loader or a runtime load code.
        if agent_proto::sandbox_env_injects(k) {
            return Err(Error::Invalid(format!("env name {k} isn't allowed in a sandbox: it makes programs load code")));
        }
        let Some(v) = v.as_str() else { return Err(Error::Invalid(format!("env {k} must be a string"))) };
        if v.chars().count() > MAX_ENV_VALUE || v.contains(['\n', '\r', '\0']) {
            return Err(Error::Invalid(format!("env {k}: one line of at most {MAX_ENV_VALUE} characters")));
        }
        total += k.len() + v.len();
        out.insert(k.clone(), v.to_string());
    }
    if total > MAX_ENV_BYTES {
        return Err(Error::Invalid(format!("env is at most {} KiB", MAX_ENV_BYTES >> 10)));
    }
    Ok(out)
}

/// A size on offer and what an hour of it is charged now.
fn size_json(code: &Code, size: &Size) -> Value {
    let mut v = json!(size);
    v["hourly"] = json!(code.sandboxes.rates(size).info());
    v
}

/// `GET …/sandboxes`: the owner's sandboxes, the sizes on offer and the limit.
async fn list(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = chat::owner(&code, &caller, &owner)?;
    let rows = store::live(code.db.sql(), &o.id)?;
    // One read for all of them, of each: this list is asked for all the time.
    let mut limits = Limits::new(&code);
    let max = limits.sandboxes(&o.id);
    let view = if caller.bot().is_some() { sandbox_summary } else { sandbox_whole };
    let temporary: std::collections::HashMap<String, TemporaryRow> =
        crate::agents::store::temporary_machines(code.db.sql(), &o.id)?.into_iter().filter_map(|m| Some((m.id, m.temporary?))).collect();
    let sandboxes: Vec<Value> = rows.iter().map(|s| view(&code, s, temporary.get(&s.machine_id), &mut limits)).collect();
    Ok(Json(json!({
        "sandboxes": sandboxes,
        "sizes": code.sandboxes.sizes().iter().map(|s| size_json(&code, s)).collect::<Vec<_>>(),
        "max": max,
        // Sleeping disk the owner's plan has for free (GB, kept all month); past it, `stopped`.
        "asleep_free_gb": limits.asleep_free_gb(&o.id),
        // roll's own (roll billing's `internal`): no limit to show, past what an owner may have of machines.
        "unlimited": max >= crate::agents::store::MAX_MACHINES as u32,
        "enabled": code.sandboxes.backend.is_some(),
        "local": code.sandboxes.local(),
        "copies": code.sandboxes.backend.as_ref().is_some_and(|b| b.copies()),
    })))
}

fn requested_size<'a>(code: &'a Code, value: Option<&Value>) -> Result<&'a Size> {
    let sizes = code.sandboxes.sizes();
    match value {
        None | Some(Value::Null) => sizes.first(),
        Some(Value::String(s)) => sizes.iter().find(|x| &x.name == s),
        Some(_) => return Err(Error::Invalid("size is a string".into())),
    }
    .ok_or_else(|| Error::Invalid(format!("size is one of {}", sizes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))))
}

/// The longest a sandbox may ask to stay up with nothing going on, in minutes.
const MAX_IDLE_MINUTES: u64 = 24 * 60;

fn idle_minutes(b: &Value) -> Result<Option<u32>> {
    match b.get("idle_minutes") {
        None | Some(Value::Null) => Ok(None),
        Some(n) => match n.as_u64().filter(|n| (1..=MAX_IDLE_MINUTES).contains(n)) {
            Some(n) => Ok(Some(n as u32)),
            None => Err(Error::Invalid(format!("idle_minutes is 1 to {MAX_IDLE_MINUTES}"))),
        },
    }
}

/// `POST …/sandboxes {name?, size?, copy_of?, env?, secrets?, project?, role?, color?, tags?, temporary?, idle_minutes?}`: a
/// machine and its sandbox (with the machine's role, colour, tags and lifetime, as `PATCH
/// …/machines/{machine}` takes them), created
/// in the background (`status: creating` until the backend runs it). On roll's machines it bills
/// its project's namespace (one of the owner's own), else the owner's: a 402 `spend_cap_reached`
/// when that account's spend cap is reached.
/// The header a bot's turn's own call names its sandbox with ([`store::by_nonce`]).
pub(crate) const NONCE_HEADER: &str = "x-roll-sandbox-nonce";

async fn create(State(code): S, caller: Caller, ext: axum::http::Extensions, headers: axum::http::HeaderMap, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    // A bot's turn's own name for the sandbox it asks for (`bots::turn::home`): only from roll's
    // own call (an automation's token, made in process for that call), never a caller's.
    let nonce = crate::credential(&headers)
        .filter(|t| t.starts_with(crate::agents::automations::TOKEN_PREFIX))
        .and_then(|_| headers.get(NONCE_HEADER)?.to_str().ok().map(str::to_string))
        .filter(|n| !n.is_empty() && n.len() <= 64);
    let o = chat::owner(&code, &caller, &owner)?;
    let name = machine_name(b.get("name"), "sandbox")?;
    let cfg = &code.config.sandboxes;
    let mut size = requested_size(&code, b.get("size"))?.clone();
    if let Some(bot) = caller.bot() {
        if b.as_object().is_none_or(|fields| fields.keys().any(|k| !matches!(k.as_str(), "name" | "size" | "temporary" | "idle_minutes"))) {
            return Err(Error::Invalid("A bot can request a sandbox by name, size, temporary and idle_minutes only.".into()));
        }
        let lifetime = match b.get("temporary") {
            None | Some(Value::Null) => None,
            Some(t) => {
                crate::agents::api::machine_patch(&json!({ "temporary": t }))?;
                Some(serde_json::from_value(t.clone()).ok().filter(|l| !matches!(l, MachineLifetime::At(_))).ok_or_else(|| Error::Invalid("A bot can make a sandbox temporary with {idle_minutes} or {idle_hours} only.".into()))?)
            }
        };
        return chat::propose(&code, bot, &o, Action::Create { name, size: size.name, lifetime, idle_minutes: idle_minutes(&b)? });
    }
    let env = parse_env(b.get("env"))?;
    // The machine's role, colour, tags and lifetime, checked before anything is made.
    let mut look = serde_json::Map::new();
    for k in ["role", "color", "tags", "temporary"] {
        if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
            look.insert(k.into(), v.clone());
        }
    }
    let look = if look.is_empty() { None } else { Some(crate::agents::api::machine_patch(&Value::Object(look))?) };
    let idle_minutes = idle_minutes(&b)?;
    let project = match b.get("project") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) if !p.is_empty() && p.len() <= 64 => Some(p.clone()),
        Some(_) => return Err(Error::Invalid("project is a workspace project's id".into())),
    };
    let backend = code.sandboxes.backend.clone().ok_or_else(|| Error::Unavailable("sandboxes aren't set up on this server".into()))?;
    // `copy_of: sbx_…`: it starts with that one's disk, at its size.
    let copy = match b.get("copy_of") {
        None | Some(Value::Null) => None,
        Some(Value::String(source)) => {
            let source = find(&code, &o.id, source)?;
            if !backend.copies() || source.backend != backend.name() {
                return Err(Error::Unprocessable("sandboxes can't be copied on this server".into()));
            }
            if source.backend_id.is_none() || source.desired == Desired::Deleted || source.status == agent_proto::SandboxStatus::Failed {
                return Err(Error::Conflict(format!("{} can't be copied: it isn't up yet, it failed or it's being deleted", source.name)));
            }
            if b.get("size").is_some_and(|v| !v.is_null()) && size.name != source.size.name {
                return Err(Error::Invalid(format!("a copy has the size of the sandbox it's of ({})", source.size.name)));
            }
            if b.get("secrets").is_some_and(|v| !v.is_null()) {
                return Err(Error::Invalid("a copy has the secrets of the sandbox it's of".into()));
            }
            size = source.size.clone();
            Some(source)
        }
        Some(_) => return Err(Error::Invalid("copy_of is a sandbox's id".into())),
    };
    let sealer = code.ai.sealer.as_ref().ok_or_else(|| Error::Unprocessable("sandboxes need ROLL_SECRET_KEY on the server".into()))?;
    if let Some(p) = &project {
        code.check_sandbox_project(&o.id, &o.name, p)?;
    }
    // Roll's machines: the account that would pay hasn't reached its spend cap.
    if backend.bills_accounts() {
        let account = code.sandbox_account(&o.id, project.as_deref()).map_err(|e| Error::Unavailable(format!("reading whose account it bills: {e}")))?;
        if let Some(limit) = code.spend_capped(&account).map_err(Error::Unavailable)? {
            return Err(Error::PlanLimited(Box::new(limit)));
        }
    }
    // roll's own account isn't held to the server's per-owner limit (roll billing says so).
    let max = code.sandbox_max(&o.id);
    let (id, machine_id, token) = (crate::new_id("sbx"), crate::new_id("mch"), new_machine_token());
    // `secrets: {project, environment}`: an environment of a project with one of the owner's
    // repos on its canvas (docs/secrets.md), under the env given explicitly. Managing the owner
    // isn't enough: the caller must be able to reveal the environment themselves. Only where they
    // came from is kept, never the values: the reconciler reads them again as the caller may at
    // each create and start.
    let (mut secrets_by, mut secrets_from) = (None, None);
    if let Some(sec) = b.get("secrets").filter(|v| !v.is_null()) {
        let field = |k: &str| sec.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
        let (Some(project), Some(environment)) = (field("project"), field("environment")) else {
            return Err(Error::Invalid("secrets is {project, environment}".into()));
        };
        let source = code.secret_env.get().ok_or_else(|| Error::Unavailable("roll secrets isn't on this server".into()))?;
        let revealed = source.for_owner(&o.name, project, environment, &format!("sandbox:{id}"), crate::Asker::on(&ext)).await.map_err(|e| match e.downcast::<crate::Refused>() {
            Ok(r) => Error::Forbidden(format!("secrets: {r}")),
            Err(e) => Error::Invalid(format!("secrets: {e}")),
        })?;
        secrets_by = Some(revealed.by);
        let as_json: serde_json::Map<String, Value> = revealed.values.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
        let values = parse_env(Some(&Value::Object(as_json))).map_err(|e| Error::Invalid(format!("the secrets of {environment} can't all go in a sandbox: {e}")))?;
        // The owner's own variable of that name wins, and isn't the copier's to take back.
        let keys = values.into_keys().filter(|k| !env.contains_key(k)).collect();
        secrets_from = Some(store::SecretsFrom { project: revealed.project, environment: environment.to_string(), keys });
    }
    // A copy starts with the env of the sandbox it's of. Its values from roll secrets stay
    // whoever copied them's: read again as they may now, and taken out once they may not.
    if let Some(source) = copy.as_ref().filter(|s| s.secrets_dropped.is_none()) {
        secrets_by = source.secrets_by.clone();
        secrets_from = source.secrets_from.clone().map(|mut f| {
            f.keys.retain(|k| !env.contains_key(k));
            f
        });
    }
    let api_url = cfg.api_url.clone().unwrap_or_else(|| code.config.api_url.clone());
    let mut full = env;
    // A plain http:// URL is the operator's own choice (local development): `roll` in the sandbox
    // takes it as given instead of refusing it.
    if api_url.starts_with("http://") {
        full.insert("ROLL_INSECURE_HTTP".into(), "true".into());
    }
    full.insert("ROLL_API_URL".into(), api_url);
    full.insert("ROLL_AGENT_TOKEN".into(), token.clone());
    full.insert("ROLL_AGENT_MACHINE".into(), machine_id.clone());
    full.insert("ROLL_AGENT_OWNER".into(), o.name.clone());
    full.insert("ROLL_AGENT_NAME".into(), name.clone());
    // Its disk is another machine's: its daemon starts there as itself, without that one's
    // threads, keys and sign-ins (agent_host's `copied`). Its home is laid out already.
    if copy.is_some() {
        full.insert("ROLL_AGENT_COPY".into(), "1".into());
    }
    // Made now, on a disk of its own, with an image known to do it: its daemon may lay its home
    // out for two users (agent_host's `user::LAYOUT_ENV`). Only roll sets it: an owner's env and
    // copied secrets never hold `ROLL_*`.
    if copy.is_none() && backend.two_users().await {
        full.insert("ROLL_AGENT_LAYOUT".into(), "two-users".into());
    }
    let sealed = sealer.seal(&seal_scope(&id), &serde_json::to_string(&full).unwrap_or_default());
    drop(full);
    let hub = code.agents.hub(&o.id);
    let order = hub.order.lock().await;
    let new = NewSandbox {
        id: &id,
        owner_id: &o.id,
        machine_id: &machine_id,
        name: &name,
        backend: backend.name(),
        size: &size,
        rates: code.sandboxes.rates(&size),
        token_hash: &hash_token(&token),
        sealed: &sealed,
        max,
        secrets_by: secrets_by.as_deref(),
        secrets_from: secrets_from.as_ref(),
        project: project.as_deref(),
        copy_of: copy.as_ref().map(|s| s.id.as_str()),
        nonce: nonce.as_deref(),
        idle_minutes,
    };
    let (s, mut m) = match store::create(code.db.sql(), &new)? {
        Created::Ok(s, m) => (s, m),
        Created::TooMany => return Err(Error::Unprocessable(format!("{owner} has {max} sandboxes; delete one first"))),
        Created::TooManyMachines => return Err(Error::Unprocessable(format!("{owner} has {} machines; remove one first", crate::agents::store::MAX_MACHINES))),
    };
    if let Some(look) = &look
        && let crate::agents::store::Updated::Machine(row) = crate::agents::store::update_machine(code.db.sql(), &o.id, &m.id, look)?
    {
        m = row;
    }
    code.publish_machine(&m);
    drop(order);
    tracing::info!(sandbox = %id, machine = %machine_id, tier = size.tier.as_str(), "sandbox create accepted");
    code.kick_sandbox(&o.id, &id);
    if m.temporary.is_some() {
        code.start_machine_expiry();
    }
    Ok((StatusCode::CREATED, Json(json!({ "sandbox": sandbox_json(&code, &s), "machine": code.machine_json(&m) }))))
}

/// The owner's live sandbox `id`.
pub(super) fn find(code: &Code, owner_id: &str, id: &str) -> Result<SandboxRow> {
    store::sandbox(code.db.sql(), id)?.filter(|s| s.owner_id == owner_id && s.deleted_at.is_none()).ok_or_else(|| Error::NotFound(format!("sandbox {id}")))
}

/// Ask for `desired`, then look at it at once.
async fn want(code: &Code, owner_id: &str, id: &str, desired: Desired) -> Result<Option<SandboxRow>> {
    if code.sandboxes.backend.is_none() {
        return Err(Error::Unavailable("sandboxes aren't set up on this server".into()));
    }
    let hub = code.agents.hub(owner_id);
    {
        let _order = hub.order.lock().await;
        match store::set_desired(code.db.sql(), owner_id, id, desired)? {
            Some((_, Some(m))) => code.publish_machine(&m),
            Some(_) => {}
            None => return Err(Error::NotFound(format!("sandbox {id}"))),
        }
    }
    if desired == Desired::Running {
        tracing::info!(sandbox = %id, "sandbox start accepted");
    }
    code.reconcile_now(owner_id, id).await
}

async fn start(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Response> {
    let o = chat::owner(&code, &caller, &owner)?;
    if let Some(bot) = caller.bot() {
        return chat::propose(&code, bot, &o, Action::Start { id }).map(IntoResponse::into_response);
    }
    Ok(lifecycle(&code, &o.id, &id, Desired::Running).await?.into_response())
}

async fn stop(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Response> {
    let o = chat::owner(&code, &caller, &owner)?;
    if let Some(bot) = caller.bot() {
        return chat::propose(&code, bot, &o, Action::Stop { id }).map(IntoResponse::into_response);
    }
    Ok(lifecycle(&code, &o.id, &id, Desired::Stopped).await?.into_response())
}

/// The owner explicitly accepts losing the running processes or sleep checkpoint. Never
/// queue that consent for a later image. Serialize with sleep, wake and delete.
async fn update(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Response> {
    let o = chat::owner(&code, &caller, &owner)?;
    if let Some(bot) = caller.bot() {
        return chat::propose(&code, bot, &o, Action::Update { id }).map(IntoResponse::into_response);
    }
    Ok(update_image(&code, &o.id, &id, None, Some(&code.bot_actor(&caller))).await?.into_response())
}

/// Move the sandbox to the backend's current image (`expected`: only if that's still it), for `by`,
/// a person. Also a bot's turn's (`by` is `None`), for the bot's own sandbox while nothing runs on
/// it (`bots::home_update`).
pub(crate) async fn update_image(code: &Code, owner_id: &str, id: &str, expected: Option<&str>, by: Option<&str>) -> Result<Json<Value>> {
    let lock = code.sandboxes.lock(id);
    let _one = lock.lock().await;
    let mut s = find(code, owner_id, id)?;
    let b = code.sandboxes.backend.as_deref().ok_or_else(|| Error::Unavailable("sandboxes aren't set up on this server".into()))?;
    let image = b.image().filter(|_| b.name() == s.backend).ok_or_else(|| Error::Conflict("This sandbox can't change images.".into()))?;
    if expected.is_some_and(|target| target != image) {
        return Err(Error::Conflict("A different image is now available. Ask for the update again.".into()));
    }
    let busy = || Error::Conflict("Wait until the sandbox finishes changing state.".into());
    let backend_id = s.backend_id.as_deref().filter(|_| s.desired != Desired::Deleted).ok_or_else(busy)?;
    let failed = |e| refused(id, e);
    let Seen { state, image: actual, .. } = b.inspect(backend_id).await.map_err(failed)?;
    if state == BackendState::Gone {
        return Err(Error::Conflict("This sandbox is no longer available.".into()));
    }
    let mut actual = actual.ok_or_else(busy)?;
    if actual.name != image {
        let running = match state {
            BackendState::Running if s.desired == Desired::Running => true,
            BackendState::Stopped | BackendState::Sleeping if s.desired.is_stopped() => false,
            _ => return Err(busy()),
        };
        // A running machine's image change reboots with its existing env. Copied variables
        // must instead go through the ordinary cold start, which checks the copier again.
        let refresh = running && s.secrets_by.is_some() && s.secrets_dropped.is_none();
        if refresh {
            b.stop(backend_id).await.map_err(failed)?;
        }
        actual = b.update_image(backend_id, &s.spec(), running && !refresh).await.map_err(failed)?;
        if running {
            code.agents.touch(&s.machine_id);
        }
        if let Some(by) = by {
            crate::bots::home_update::updated_by(code, by, &s, &actual.name);
        }
    }
    if s.image.as_ref() != Some(&actual.name) || s.image_pending() != actual.pending {
        code.save_sandbox_image(&mut s, actual).await?;
    }
    code.kick_sandbox(owner_id, id);
    Ok(Json(sandbox_json(code, &find(code, owner_id, id)?)))
}

/// Why its backend didn't change the sandbox, as its owner reads it.
fn refused(id: &str, e: BackendError) -> Error {
    match e {
        BackendError::Ours(why) => Error::Conflict(why),
        BackendError::Limited(limit, _) => Error::PlanLimited(Box::new(limit)),
        e => {
            tracing::warn!(sandbox = %id, error = %e, "updating a sandbox");
            Error::Unavailable("Couldn't update the sandbox. Try again later.".into())
        }
    }
}

#[derive(Deserialize)]
struct DiskBody {
    gb: Option<u32>,
    max_gb: Option<u32>,
}

/// `POST …/sandboxes/{id}/disk {gb?, max_gb?}`: a larger disk now, and how large it may get by
/// itself. Nothing on it stops.
async fn disk(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, Json(b): Json<DiskBody>) -> Result<Response> {
    let o = chat::owner(&code, &caller, &owner)?;
    if let Some(bot) = caller.bot() {
        return chat::propose(&code, bot, &o, Action::Disk { id, gb: b.gb, max_gb: b.max_gb }).map(IntoResponse::into_response);
    }
    Ok(resize_disk(&code, &o.id, &id, b.gb, b.max_gb).await?.into_response())
}

/// The sandbox, whose disk is asked to be `gb` and to grow up to `max_gb`: within what its size
/// and its plan allow, and never smaller than it is.
fn check_disk(code: &Code, owner_id: &str, id: &str, gb: Option<u32>, max_gb: Option<u32>) -> Result<SandboxRow> {
    let s = find(code, owner_id, id)?;
    if gb.or(max_gb).is_none() {
        return Err(Error::Invalid("gb or max_gb is required".into()));
    }
    if s.disk_max_gb.is_none() {
        return Err(Error::Conflict("This sandbox's disk can't change its size.".into()));
    }
    let limit = code.sandbox_disk_limit(&s);
    if let Some(n) = [gb, max_gb].into_iter().flatten().find(|n| *n == 0 || *n > limit) {
        return Err(Error::Unprocessable(format!("This sandbox's disk can be up to {limit} GB, not {n}.")));
    }
    if gb.is_some_and(|gb| gb < s.size.disk_gb) {
        return Err(Error::Unprocessable(format!("A disk only gets larger: this one is {} GB.", s.size.disk_gb)));
    }
    Ok(s)
}

async fn resize_disk(code: &Code, owner_id: &str, id: &str, gb: Option<u32>, max_gb: Option<u32>) -> Result<Json<Value>> {
    let lock = code.sandboxes.lock(id);
    let _one = lock.lock().await;
    let s = check_disk(code, owner_id, id, gb, max_gb)?;
    let b = code.sandboxes.backend.as_deref().filter(|b| b.name() == s.backend).ok_or_else(|| Error::Unavailable("sandboxes aren't set up on this server".into()))?;
    let backend_id = s.backend_id.as_deref().filter(|_| s.desired != Desired::Deleted).ok_or_else(|| Error::Conflict("Wait until the sandbox finishes changing state.".into()))?;
    let disk = b.resize_disk(backend_id, gb.filter(|gb| *gb != s.size.disk_gb), max_gb).await.map_err(|e| refused(id, e))?;
    let disk = code.within_plan(&s, disk);
    {
        let hub = code.agents.hub(owner_id);
        let _order = hub.order.lock().await;
        if let Some(m) = store::set_disk(code.db.sql(), id, disk)? {
            code.publish_machine(&m);
        }
    }
    // What an hour of it costs now.
    code.kick_sandbox(owner_id, id);
    Ok(Json(sandbox_json(code, &find(code, owner_id, id)?)))
}

async fn lifecycle(code: &Code, owner_id: &str, id: &str, desired: Desired) -> Result<Json<Value>> {
    let s = find(code, owner_id, id)?;
    if s.desired == Desired::Deleted {
        return Err(Error::Conflict(format!("sandbox {id} is being deleted")));
    }
    // Stopped by hand, a temporary one has its idle time from now.
    if desired == Desired::Stopped
        && let Some(m) = crate::agents::store::machine(code.db.sql(), &s.machine_id)?
    {
        crate::agents::api::used(code, &m).await;
    }
    let s = want(code, owner_id, id, desired).await?.ok_or_else(|| Error::NotFound(format!("sandbox {id}")))?;
    Ok(Json(sandbox_json(code, &s)))
}

/// `DELETE …/sandboxes/{id}`: the backend deletes it and its data, and its machine goes. 204 once
/// done; 202 with the sandbox (`deleting`) while the backend is still at it.
async fn remove(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Response> {
    let o = chat::owner(&code, &caller, &owner)?;
    if let Some(bot) = caller.bot() {
        return chat::propose(&code, bot, &o, Action::Delete { id }).map(IntoResponse::into_response);
    }
    find(&code, &o.id, &id)?;
    match want(&code, &o.id, &id, Desired::Deleted).await? {
        Some(s) if s.deleted_at.is_none() => Ok((StatusCode::ACCEPTED, Json(sandbox_json(&code, &s))).into_response()),
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

#[derive(Deserialize)]
struct MonthQuery {
    month: Option<String>,
}

/// Takes the plan's free sleeping disk (`free_gb`) off a month's rows, as roll billing's statement
/// does (`roll_billing::machines::asleep_free`), every sandbox by the same share.
fn free_asleep(code: &Code, rows: &mut [store::UsageRow], free_gb: u32, month: &str) {
    let month_ms = roll_billing::period_ms(month);
    let sizes = code.sandboxes.sizes();
    // Each one's GB-milliseconds asleep, and what they come to at list price.
    let asleep: Vec<(i64, i64)> = rows
        .iter()
        .map(|u| {
            sizes.iter().find(|s| s.name == u.size).map_or((0, 0), |s| {
                // Its disk may have grown since it was made.
                let s = &Size { disk_gb: u.disk_gb.unwrap_or(s.disk_gb), ..s.clone() };
                let list = code.sandboxes.rates(s).stopped().price() as i128 * u.stopped_ms as i128 / 3_600_000;
                (s.disk_gb as i64 * u.stopped_ms, list as i64)
            })
        })
        .collect();
    let used = asleep.iter().map(|(gb_ms, _)| gb_ms).sum();
    for (u, (_, list)) in rows.iter_mut().zip(asleep) {
        u.price_nanos -= roll_billing::machines::asleep_free(list, used, free_gb, month_ms).min(u.price_nanos);
    }
}

/// `GET …/sandboxes/usage?month=YYYY-MM`: each sandbox's time and what it's charged.
async fn usage(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<MonthQuery>) -> Result<Json<Value>> {
    let o = chat::owner(&code, &caller, &owner)?;
    let month = match q.month.as_deref() {
        Some(m) if m.len() == 7 && m.as_bytes()[4] == b'-' && m.chars().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit()) => m.to_string(),
        Some(m) => return Err(Error::Invalid(format!("month is YYYY-MM, not {m}"))),
        None => crate::ai::month_of(crate::db::now()),
    };
    let mut rows = store::usage(code.db.sql(), &o.id, &month)?;
    if let Some(gb) = code.asleep_free_gb(&o.id) {
        free_asleep(&code, &mut rows, gb, &month);
    }
    let hours = |ms: i64| (ms as f64 / 36_000.0).round() / 100.0;
    // Amounts are summed in nano-dollars and rounded once, so the totals are the rows' sums.
    let amounts = |running: i64, stopped: i64, price: i64| {
        json!({
            "running_ms": running,
            "running_hours": hours(running),
            "stopped_ms": stopped,
            "stopped_hours": hours(stopped),
            "price_usd": usd(price),
        })
    };
    let (mut running, mut stopped, mut price) = (0i64, 0i64, 0i64);
    let sandboxes: Vec<Value> = rows
        .iter()
        .map(|u| {
            (running, stopped, price) = (running + u.running_ms, stopped + u.stopped_ms, price + u.price_nanos);
            let mut v = amounts(u.running_ms, u.stopped_ms, u.price_nanos);
            v["sandbox"] = json!(u.sandbox_id);
            v["name"] = json!(u.name);
            v["size"] = json!(u.size);
            v
        })
        .collect();
    Ok(Json(json!({
        "owner": o.name,
        "month": month,
        "sandboxes": sandboxes,
        "totals": amounts(running, stopped, price),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_is_checked() {
        let ok = parse_env(Some(&json!({ "ANTHROPIC_API_KEY": "sk-ant-x", "OPENAI_BASE_URL": "https://x" }))).unwrap();
        assert_eq!(ok.len(), 2);
        assert!(parse_env(None).unwrap().is_empty());
        for bad in [
            json!("x"),
            json!({ "lower": "x" }),
            json!({ "1X": "x" }),
            json!({ "ROLL_AGENT_TOKEN": "x" }),
            json!({ "PATH": "/x" }),
            json!({ "LD_PRELOAD": "/home/roll/x.so" }),
            json!({ "GCONV_PATH": "/x" }),
            json!({ "NODE_OPTIONS": "--require /x" }),
            json!({ "A": 1 }),
            json!({ "A": "two\nlines" }),
            json!({ "A": "x".repeat(MAX_ENV_VALUE + 1) }),
        ] {
            assert!(parse_env(Some(&bad)).is_err(), "{bad}");
        }
        let many: serde_json::Map<String, Value> = (0..=MAX_ENV).map(|i| (format!("K{i}"), json!("v"))).collect();
        assert!(parse_env(Some(&Value::Object(many))).is_err());
    }
}
