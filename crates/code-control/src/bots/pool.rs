//! An org's pool (docs/code/bots.md §6.3, §8.2): its members' subscriptions in one CLIProxyAPI
//! on a machine or sandbox the org names, run by its daemon through the `pool.*` commands. A
//! sandbox hosts one only when its daemon says it can (`MachineInfo::pool`: the image's pinned
//! release), and stays awake while a pool turn runs (`hosts_live_pool`).
//!
//! - **Nothing here holds a sign-in or a key.** A member's pasted sign-in address arrives sealed
//!   in the browser to the host's `seal_key` and goes to the host as it came; a bot home's client
//!   key is minted on the host and sealed there to the home, and passed on per turn in `bot.start`.
//!   The relay checks only the boxes' shape. `pool_accounts` holds what the proxy reports as
//!   non-secret: a name, a provider, health.
//! - **Read on every use, cached nowhere**: the pool's row, each account's member's membership,
//!   the host's status (`pool.status` before every pool turn). A member taken out of the org has
//!   their account deleted from the pool before the next pool turn runs.
//! - **Who**: members manage their own accounts (on/off, label, cap); admins order and switch
//!   accounts and set the pool up; bots manage nothing. The org's own bots run on it, and with
//!   `bots_and_members` the org's machines an admin puts on it.
//! - **Machines on the pool** (§6.3): a machine of the org gets a forwarded port to the pool
//!   (`forward.listen`, carried by the relay: `agents/tunnel.rs`), a client key of its own sealed
//!   by the host straight to it, and the endpoint `roll-pool` at its forwarded port. `pool_machines`
//!   holds who's on it and the client's id, never a key; a bot home a pool turn forwarded a port
//!   for is there too (`home`).

use super::api::{admin_owner, member_owner};
use super::{audit, parse_json};
use crate::agents::sandbox::store as sandboxes;
use crate::agents::store::{self as machines, MachineRow};
use crate::api::Body;
use crate::db::now;
use crate::model::{Owner, OwnerKind};
use crate::{Caller, Code, Error, Result, new_id};
use agent_proto::{
    BotPool, Command, EndpointKind, EndpointSpec, ErrorCode, KeyChange, PoolAccountSettings, PoolAccountState, PoolSettings, PoolStatus, PoolStrategy, ProviderId, Reply, SealedSecret,
    TunnelTarget, pool_limits, tunnel_limits,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- An org's pool (§6.3). `base_url` is how the org's other machines reach it (the host's
-- `[pool] url`; '' = only the host itself), `local_url` the host's own loopback address.
CREATE TABLE IF NOT EXISTS bot_pools (
    owner_id TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    host TEXT NOT NULL,
    base_url TEXT NOT NULL DEFAULT '',
    local_url TEXT NOT NULL DEFAULT '',
    proxy_version TEXT NOT NULL DEFAULT '',
    pool_for TEXT NOT NULL DEFAULT 'bots',
    join_policy TEXT NOT NULL DEFAULT 'own_choice',
    strategy TEXT NOT NULL DEFAULT 'round_robin',
    when_limited TEXT NOT NULL DEFAULT 'hold',
    fallback_endpoint TEXT,
    max_live INTEGER,
    monthly_usd REAL,
    error TEXT,
    checked_at INTEGER,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
-- An account in the pool: only what the proxy reports as non-secret. Never a token.
CREATE TABLE IF NOT EXISTS pool_accounts (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    member TEXT,
    added_by TEXT NOT NULL,
    provider TEXT NOT NULL,
    label TEXT NOT NULL,
    proxy_name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    priority INTEGER NOT NULL DEFAULT 0,
    weight INTEGER NOT NULL DEFAULT 1,
    cap_percent INTEGER NOT NULL DEFAULT 50,
    health TEXT NOT NULL DEFAULT '{}',
    requests INTEGER,
    checked_at INTEGER,
    created_at INTEGER NOT NULL,
    removed_at INTEGER,
    UNIQUE (owner_id, proxy_name)
);
-- The machines that reach the pool through the relay (§6.3, "Machines on the pool"): `member`, put
-- on it by an admin; `home`, a bot home a pool turn forwarded a port for. `client` is the host's
-- id for its key (never the key); NULL while joining failed (`error`).
CREATE TABLE IF NOT EXISTS pool_machines (
    owner_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    client TEXT,
    providers TEXT NOT NULL DEFAULT '[]',
    port INTEGER,
    joined_by TEXT NOT NULL,
    joined_at INTEGER NOT NULL,
    error TEXT,
    PRIMARY KEY (owner_id, machine_id, kind)
);
-- A member's sign-in in progress (5 minutes): the proxy's OAuth state, never a code.
CREATE TABLE IF NOT EXISTS pool_signins (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    started_by TEXT NOT NULL,
    member TEXT,
    provider TEXT NOT NULL,
    proxy_state TEXT NOT NULL,
    url TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'wait',
    error TEXT,
    account_id TEXT,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/pool", get(show).post(create).patch(edit).delete(remove))
        .route("/v1/code/agents/{owner}/bots/pool/signins", post(signin_start))
        .route("/v1/code/agents/{owner}/bots/pool/signins/{id}", get(signin_show).delete(signin_cancel))
        .route("/v1/code/agents/{owner}/bots/pool/signins/{id}/finish", post(signin_finish))
        .route("/v1/code/agents/{owner}/bots/pool/accounts/{id}", patch(account_edit).delete(account_remove))
        .route("/v1/code/agents/{owner}/bots/pool/machines", post(machine_join))
        .route("/v1/code/agents/{owner}/bots/pool/machines/{machine}", delete(machine_leave))
}

// ── rows ──

#[derive(Clone, Debug)]
pub(crate) struct PoolRow {
    pub owner_id: String,
    pub state: String,
    pub host: Value,
    pub proxy_version: String,
    pub pool_for: String,
    pub join_policy: String,
    pub strategy: String,
    pub when_limited: String,
    pub fallback_endpoint: Option<String>,
    pub max_live: Option<i64>,
    pub monthly_usd: Option<f64>,
    pub error: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const POOL_COLS: &str = "owner_id, state, host, proxy_version, pool_for, join_policy, strategy, when_limited, fallback_endpoint, max_live, monthly_usd, error, \
     created_by, created_at, updated_at";

/// The org's pool, read now.
pub(crate) fn pool_of(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Option<PoolRow>> {
    db.query_row(&format!("SELECT {POOL_COLS} FROM bot_pools WHERE owner_id = ?"), [owner_id], |r| {
        Ok(PoolRow {
            owner_id: r.get(0)?,
            state: r.get(1)?,
            host: parse_json(&r.get::<_, String>(2)?, json!({})),
            proxy_version: r.get(3)?,
            pool_for: r.get(4)?,
            join_policy: r.get(5)?,
            strategy: r.get(6)?,
            when_limited: r.get(7)?,
            fallback_endpoint: r.get(8)?,
            max_live: r.get(9)?,
            monthly_usd: r.get(10)?,
            error: r.get(11)?,
            created_by: r.get(12)?,
            created_at: r.get(13)?,
            updated_at: r.get(14)?,
        })
    })
    .optional()
}

/// Whether an org has a pool its bots can be decided onto (§3.1's `auto`).
pub(crate) fn has_pool(db: &code_sql::Db, owner_id: &str) -> bool {
    db.query_row("SELECT COUNT(*) FROM bot_pools WHERE owner_id = ? AND state != 'removing'", [owner_id], |r| r.get::<_, i64>(0)).is_ok_and(|n| n > 0)
}

#[derive(Clone, Debug)]
pub(crate) struct AccountRow {
    pub id: String,
    pub member: Option<String>,
    pub added_by: String,
    pub provider: String,
    pub label: String,
    pub proxy_name: String,
    pub enabled: bool,
    pub priority: i64,
    pub weight: i64,
    pub cap_percent: i64,
    pub health: Value,
    pub created_at: i64,
}

const ACCOUNT_COLS: &str = "id, member, added_by, provider, label, proxy_name, enabled, priority, weight, cap_percent, health, created_at";

fn account_row(r: &code_sql::Row<'_>) -> code_sql::Result<AccountRow> {
    Ok(AccountRow {
        id: r.get(0)?,
        member: r.get(1)?,
        added_by: r.get(2)?,
        provider: r.get(3)?,
        label: r.get(4)?,
        proxy_name: r.get(5)?,
        enabled: r.get::<_, i64>(6)? != 0,
        priority: r.get(7)?,
        weight: r.get(8)?,
        cap_percent: r.get(9)?,
        health: parse_json(&r.get::<_, String>(10)?, json!({})),
        created_at: r.get(11)?,
    })
}

/// The pool's accounts (not removed), in routing order.
pub(crate) fn accounts_of(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<AccountRow>> {
    db.query(&format!("SELECT {ACCOUNT_COLS} FROM pool_accounts WHERE owner_id = ? AND removed_at IS NULL ORDER BY priority DESC, created_at"), [owner_id], account_row)
}

fn account_of(db: &code_sql::Db, owner_id: &str, id: &str) -> Result<AccountRow> {
    db.query_row(&format!("SELECT {ACCOUNT_COLS} FROM pool_accounts WHERE owner_id = ? AND id = ? AND removed_at IS NULL"), params![owner_id, id], account_row)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("pool account {id}")))
}

impl AccountRow {
    fn settings(&self) -> PoolAccountSettings {
        PoolAccountSettings { enabled: self.enabled, priority: self.priority as i32, weight: self.weight as u32, cap_percent: self.cap_percent as u8 }
    }

    /// Its health's state, its member's switch over what the host last said.
    pub(crate) fn state(&self) -> PoolAccountState {
        if !self.enabled {
            return PoolAccountState::Off;
        }
        serde_json::from_value(self.health["state"].clone()).unwrap_or_default()
    }
}

// ── who ──

/// The caller as a person of their own (`own_…`), when they are one.
fn person(code: &Code, caller: &Caller) -> Option<String> {
    match caller {
        Caller::Owner { id, bot: None, .. } if caller.agent().is_none() && code.db.owner_by_id(id).ok().flatten().is_some_and(|o| o.kind == OwnerKind::User) => Some(id.clone()),
        _ => None,
    }
}

/// Whether `member` is one of the org's members now (asked every time).
pub(crate) fn still_member(code: &Code, org_id: &str, member: &str) -> Result<bool> {
    Ok(code.orgs_of_owner(member)?.get(org_id).is_some())
}

fn unreachable(text: impl Into<String>) -> Error {
    Error::Coded(503, "pool_unreachable", text.into())
}

fn org_of(code: &Code, caller: &Caller, owner: &str, admin: bool) -> Result<Owner> {
    let o = if admin { admin_owner(code, caller, owner)? } else { member_owner(code, caller, owner)? };
    if caller.bot().is_some() {
        return Err(Error::Forbidden("a bot can't use the pool's routes".into()));
    }
    Ok(o)
}

fn pool_or_404(code: &Code, o: &Owner) -> Result<PoolRow> {
    pool_of(code.db.sql(), &o.id)?.ok_or_else(|| Error::Coded(404, "no_pool", format!("{} has no pool.", o.name)))
}

fn host_of(code: &Code, p: &PoolRow) -> Result<MachineRow> {
    let id = p.host["id"].as_str().unwrap_or_default();
    match machines::machine(code.db.sql(), id)? {
        Some(m) if m.owner_id == p.owner_id && !m.revoked => Ok(m),
        _ => Err(unreachable("the pool's machine was removed: an admin can remove the pool and set it up on another")),
    }
}

// ── the host ──

/// Sends `cmd` to the pool's host. `id` names the command (a fresh suffix is added unless it's
/// a retry-safe query). A host that's away is a 503 `pool_unreachable`.
async fn host_command(code: &Code, host: &MachineRow, id: &str, by: &str, cmd: Command) -> Result<Reply> {
    let id = if cmd.is_query() { format!("pool_{id}") } else { format!("pool_{id}_{}", new_id("c").trim_start_matches("c_")) };
    match code.machine_command(host, id, by.to_string(), cmd, None).await {
        Reply::Error(e) => Err(match e.code {
            ErrorCode::MachineOffline | ErrorCode::Timeout => unreachable(format!("the pool's machine, {}, is offline.", host.name)),
            ErrorCode::NotFound => Error::Coded(409, "pool_not_set_up", format!("the pool isn't set up on {}: {}", host.name, e.message)),
            ErrorCode::Invalid => Error::Coded(400, "pool_refused", e.message),
            _ => Error::Unprocessable(format!("the pool's machine refused: {}", e.message)),
        }),
        r => Ok(r),
    }
}

fn settings_of(p: &PoolRow) -> PoolSettings {
    PoolSettings { strategy: PoolStrategy::parse(&p.strategy).unwrap_or_default() }
}

/// Keeps what `pool.status` said: the pool's state and each account's health. Accounts the host
/// no longer has are marked removed.
fn keep_status(code: &Code, owner_id: &str, status: &PoolStatus) -> Result<()> {
    let at = now();
    code.db.sql().write(|c| -> code_sql::Result<()> {
        let state = if status.running { "ready" } else { "unreachable" };
        c.execute(
            "UPDATE bot_pools SET state = CASE WHEN state = 'removing' THEN state ELSE ? END, base_url = ?, local_url = ?, proxy_version = ?, error = ?, checked_at = ? WHERE owner_id = ?",
            params![state, status.url.clone().unwrap_or_default(), status.local_url, status.version, status.error, at, owner_id],
        )?;
        if !status.running {
            return Ok(());
        }
        for a in &status.accounts {
            c.execute(
                "UPDATE pool_accounts SET health = ?, requests = ?, checked_at = ? WHERE owner_id = ? AND proxy_name = ? AND removed_at IS NULL",
                params![serde_json::to_string(&a.health).unwrap_or_default(), a.requests.map(|n| n as i64), at, owner_id, a.name],
            )?;
        }
        let names: Vec<String> = c.query("SELECT proxy_name FROM pool_accounts WHERE owner_id = ? AND removed_at IS NULL", [owner_id], |r| r.get(0))?;
        for gone in names.iter().filter(|n| !status.accounts.iter().any(|a| &a.name == *n)) {
            c.execute("UPDATE pool_accounts SET removed_at = ? WHERE owner_id = ? AND proxy_name = ? AND removed_at IS NULL", params![at, owner_id, gone])?;
        }
        Ok(())
    })?;
    Ok(())
}

/// The host's status now (setting the pool up again first when it isn't ready), kept.
pub(crate) async fn refresh(code: &Code, p: &PoolRow, by: &str) -> Result<PoolStatus> {
    let host = host_of(code, p)?;
    let cmd = if p.state == "ready" { Command::PoolStatus {} } else { Command::PoolSetup { settings: settings_of(p) } };
    let status = match host_command(code, &host, &format!("status_{}", p.owner_id), by, cmd).await {
        Ok(Reply::PoolStatus(s)) => s,
        Ok(_) => return Err(Error::Unprocessable("the pool's machine didn't answer with its status".into())),
        Err(e) => {
            let msg = e.to_string();
            let _ = code.db.sql().execute("UPDATE bot_pools SET state = CASE WHEN state = 'removing' THEN state ELSE 'unreachable' END, error = ? WHERE owner_id = ?", params![msg, p.owner_id]);
            return Err(e);
        }
    };
    keep_status(code, &p.owner_id, &status)?;
    Ok(status)
}

/// Deletes from the pool the accounts of people who aren't the org's members any more (their
/// sign-ins go from the host's disk), before anything else uses it.
pub(crate) async fn drop_leavers(code: &Code, p: &PoolRow) -> Result<()> {
    for a in accounts_of(code.db.sql(), &p.owner_id)? {
        let Some(member) = &a.member else { continue };
        if still_member(code, &p.owner_id, member)? {
            continue;
        }
        let host = host_of(code, p)?;
        host_command(code, &host, &format!("leaver_{}", a.id), super::OPERATOR, Command::PoolAccountRemove { account: a.proxy_name.clone() }).await?;
        code.db.sql().write(|c| -> code_sql::Result<()> {
            c.execute("UPDATE pool_accounts SET removed_at = ? WHERE id = ? AND removed_at IS NULL", params![now(), a.id])?;
            audit(c, &p.owner_id, None, super::OPERATOR, "pool.account.remove", &json!({ "account": a.id, "why": "left the org" }))
        })?;
    }
    Ok(())
}

// ── shapes (§10.6) ──

fn account_json(code: &Code, a: &AccountRow) -> Value {
    let mut health = a.health.clone();
    if !health.is_object() {
        health = json!({});
    }
    health["state"] = json!(a.state());
    for (k, d) in [("windows", json!([])), ("recovery_stage", Value::Null), ("checked_at", Value::Null)] {
        if health.get(k).is_none() {
            health[k] = d;
        }
    }
    json!({
        "id": a.id,
        "member": a.member.as_deref().map(|m| code.owner_name_of(m)),
        "added_by": code.owner_name_of(&a.added_by),
        "provider": a.provider,
        "label": a.label,
        "enabled": a.enabled,
        "priority": a.priority,
        "weight": a.weight,
        "cap_percent": a.cap_percent,
        "health": health,
        "requests_today": Value::Null,
        "created_at": a.created_at,
    })
}

/// Turns on the pool now, and how many it takes at once: `max_live`, else two per account in
/// good standing.
fn live_and_limit(code: &Code, p: &PoolRow) -> Result<(i64, i64)> {
    let serving = accounts_of(code.db.sql(), &p.owner_id)?.iter().filter(|a| a.state().serves()).count() as i64;
    Ok((live_turns(code, &p.owner_id, None)?, p.max_live.unwrap_or(2 * serving)))
}

/// Live turns on the org's pool (dispatching to stopping), `except` one.
fn live_turns(code: &Code, owner_id: &str, except: Option<&str>) -> Result<i64> {
    let rows: Vec<(String, Option<String>)> = code.db.sql().query(
        "SELECT t.id, t.credential FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id \
         WHERE t.state IN ('dispatching', 'running', 'waiting', 'stopping') AND b.owner_id = ? AND t.credential IS NOT NULL",
        [owner_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(rows.iter().filter(|(id, c)| Some(id.as_str()) != except && parse_json(c.as_deref().unwrap_or("{}"), Value::Null)["mode"] == "pool").count() as i64)
}

/// Whether `machine` hosts a pool with a turn on it now: a sandbox host doesn't go to sleep under
/// a pool turn running on another home (only commands and its own threads keep it up otherwise).
pub(crate) fn hosts_live_pool(code: &Code, machine: &str) -> Result<bool> {
    let pools: Vec<(String, String)> = code.db.sql().query("SELECT owner_id, host FROM bot_pools WHERE state != 'removing'", params![], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for (owner_id, host) in pools {
        if parse_json(&host, json!({}))["id"] == machine && live_turns(code, &owner_id, None)? > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn pool_json(code: &Code, p: &PoolRow, caller: &Caller) -> Result<Value> {
    let admin = Code::manages(caller, &p.owner_id);
    let me = person(code, caller);
    let accounts: Vec<Value> = accounts_of(code.db.sql(), &p.owner_id)?
        .iter()
        .filter(|a| admin || (a.member.is_some() && a.member == me))
        .map(|a| account_json(code, a))
        .collect();
    let host = host_of(code, p).ok();
    let (live, live_limit) = live_and_limit(code, p)?;
    let machines: Vec<Value> = if admin {
        members_of(code.db.sql(), &p.owner_id)?
            .iter()
            .map(|m| {
                let name = machines::machine(code.db.sql(), &m.machine).ok().flatten().map(|r| r.name);
                json!({ "machine": m.machine, "name": name, "providers": m.providers, "joined_at": m.joined_at, "error": m.error })
            })
            .collect()
    } else {
        Vec::new()
    };
    let seal_key = host.as_ref().and_then(|h| h.info.as_ref()).and_then(|i| i.seal_key.clone()).unwrap_or_default();
    Ok(json!({
        "state": p.state,
        "host": {
            "kind": if p.host["kind"] == "sandbox" { "sandbox" } else { "machine" },
            "id": p.host["id"],
            "label": host.as_ref().map_or_else(|| "a removed machine".to_string(), |h| h.name.clone()),
        },
        "proxy_version": p.proxy_version,
        "pool_for": p.pool_for,
        "join_policy": p.join_policy,
        "strategy": p.strategy,
        "when_limited": p.when_limited,
        "fallback_endpoint": p.fallback_endpoint,
        "max_live": p.max_live,
        "monthly_usd": p.monthly_usd,
        "live": live,
        "live_limit": live_limit,
        "seal_key": seal_key,
        "error": p.error,
        "accounts": accounts,
        "machines": machines,
        "created_by": code.owner_name_of(&p.created_by),
        "created_at": p.created_at,
        "updated_at": p.updated_at,
    }))
}

// ── the pool ──

/// `GET …/bots/pool`: the pool, its health read from the host when it's there. An asleep sandbox
/// host is woken only to set the pool up again, never just to be looked at: a ready pool shows
/// what it last said until a pool turn wakes it.
async fn show(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, false)?;
    let p = pool_or_404(&code, &o)?;
    if p.state != "removing" && host_of(&code, &p).is_ok_and(|h| code.agents.online(&h.id) || (h.sandbox.is_some() && p.state != "ready")) {
        let by = caller.identity().unwrap_or_default();
        if refresh(&code, &p, &by).await.is_ok() {
            let _ = drop_leavers(&code, &p).await;
        }
    }
    Ok(Json(pool_json(&code, &pool_or_404(&code, &o)?, &caller)?))
}

/// `POST …/bots/pool {host}`: the pool's row, then `pool.setup` on the host.
async fn create(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let o = org_of(&code, &caller, &owner, true)?;
    if o.kind != OwnerKind::Org {
        return Err(Error::Coded(400, "not_an_org", "A pool is an org's: a person's bots run on their own plan.".into()));
    }
    let id = b["host"]["id"].as_str().unwrap_or_default();
    let host = match b["host"]["kind"].as_str() {
        Some("machine") => match machines::machine(code.db.sql(), id)? {
            Some(m) if m.owner_id == o.id && !m.revoked => m,
            _ => return Err(Error::Coded(400, "not_your_machine", format!("{id} isn't one of {}'s machines.", o.name))),
        },
        // A sandbox by its own id (`sbx_…`) or its machine's.
        Some("sandbox") => {
            let sandbox = if id.starts_with("sbx_") { sandboxes::sandbox(code.db.sql(), id)? } else { sandboxes::by_machine(code.db.sql(), id)? };
            let machine = match sandbox.filter(|s| s.owner_id == o.id && s.deleted_at.is_none()) {
                Some(s) => machines::machine(code.db.sql(), &s.machine_id)?,
                None => None,
            };
            match machine {
                Some(m) if m.owner_id == o.id && !m.revoked => m,
                _ => return Err(Error::Coded(400, "not_your_sandbox", format!("{id} isn't one of {}'s sandboxes.", o.name))),
            }
        }
        _ => return Err(Error::Invalid("host is {kind: \"machine\" | \"sandbox\", id}".into())),
    };
    // A sandbox hosts it only when its daemon said it can run the proxy (the image's pinned
    // release, `[pool]`), not because roll expects the image to have it.
    if host.sandbox.is_some() {
        match host.info.as_ref().map(|i| i.pool.as_deref()) {
            None => return Err(Error::Coded(400, "pool_sandbox", format!("{} hasn't connected yet: make the pool on it once it's up.", host.name))),
            Some(None) => {
                return Err(Error::Coded(400, "pool_sandbox", format!("{} runs an image without the pool's proxy: delete it and rent a new sandbox for the pool.", host.name)));
            }
            Some(Some(_)) => {}
        }
    }
    let by = code.bot_actor(&caller);
    let at = now();
    let host_json = json!({ "kind": if host.sandbox.is_some() { "sandbox" } else { "machine" }, "id": host.id });
    let made = code.db.sql().write(|c| -> code_sql::Result<bool> {
        if c.query_row("SELECT COUNT(*) FROM bot_pools WHERE owner_id = ?", [o.id.as_str()], |r| r.get::<_, i64>(0))? > 0 {
            return Ok(false);
        }
        c.execute(
            "INSERT INTO bot_pools (owner_id, state, host, created_by, created_at, updated_at) VALUES (?, 'creating', ?, ?, ?, ?)",
            params![o.id, host_json.to_string(), by, at, at],
        )?;
        audit(c, &o.id, None, &by, "pool.create", &json!({ "host": host.id }))?;
        Ok(true)
    })?;
    if !made {
        return Err(Error::Coded(409, "pool_exists", format!("{} has a pool already.", o.name)));
    }
    let p = pool_or_404(&code, &o)?;
    // Set up now when the host's there; otherwise the next read or pool turn does it.
    let _ = refresh(&code, &p, &caller.identity().unwrap_or_default()).await;
    Ok((StatusCode::CREATED, Json(pool_json(&code, &pool_or_404(&code, &o)?, &caller)?)))
}

/// `PATCH …/bots/pool`: the admin's settings; the routing goes to the host.
async fn edit(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, true)?;
    let mut p = pool_or_404(&code, &o)?;
    let pick = |k: &str, options: &[&str], into: &mut String| -> Result<()> {
        match b.get(k) {
            None | Some(Value::Null) => Ok(()),
            Some(Value::String(s)) if options.contains(&s.as_str()) => {
                *into = s.clone();
                Ok(())
            }
            Some(_) => Err(Error::Invalid(format!("{k} is one of {}", options.join(", ")))),
        }
    };
    let before_strategy = p.strategy.clone();
    pick("pool_for", &["bots", "bots_and_members"], &mut p.pool_for)?;
    pick("join_policy", &["own_choice", "org_accounts"], &mut p.join_policy)?;
    pick("strategy", &["round_robin", "fill_first", "weighted"], &mut p.strategy)?;
    pick("when_limited", &["hold", "fallback"], &mut p.when_limited)?;
    if p.pool_for == "bots" && !members_of(code.db.sql(), &o.id)?.is_empty() {
        return Err(Error::Coded(409, "machines_on_pool", "Machines are on the pool: disconnect them first, then it can serve the bots alone.".into()));
    }
    match b.get("fallback_endpoint") {
        None => {}
        Some(Value::Null) => p.fallback_endpoint = None,
        Some(Value::String(e)) if super::credential::endpoint_name(&code, &o.id, e).is_some() => p.fallback_endpoint = Some(e.clone()),
        Some(_) => return Err(Error::Coded(400, "no_endpoint", "fallback_endpoint is one of the org's keys (Settings → Keys).".into())),
    }
    if p.when_limited == "fallback" && p.fallback_endpoint.is_none() {
        return Err(Error::Coded(400, "no_endpoint", "Falling back needs a key to fall back to: pick one as fallback_endpoint.".into()));
    }
    match b.get("max_live") {
        None => {}
        Some(Value::Null) => p.max_live = None,
        Some(v) => p.max_live = Some(v.as_i64().filter(|n| (1..=1000).contains(n)).ok_or_else(|| Error::Invalid("max_live is 1 to 1000, or null".into()))?),
    }
    match b.get("monthly_usd") {
        None => {}
        Some(Value::Null) => p.monthly_usd = None,
        Some(v) => p.monthly_usd = Some(v.as_f64().filter(|n| *n >= 0.0 && n.is_finite()).ok_or_else(|| Error::Invalid("monthly_usd is a number of dollars, or null".into()))?),
    }
    if p.strategy != before_strategy && p.state == "ready" {
        let host = host_of(&code, &p)?;
        host_command(&code, &host, &format!("settings_{}", o.id), &caller.identity().unwrap_or_default(), Command::PoolSettings { settings: settings_of(&p) }).await?;
    }
    let by = code.bot_actor(&caller);
    code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute(
            "UPDATE bot_pools SET pool_for = ?, join_policy = ?, strategy = ?, when_limited = ?, fallback_endpoint = ?, max_live = ?, monthly_usd = ?, updated_at = ? WHERE owner_id = ?",
            params![p.pool_for, p.join_policy, p.strategy, p.when_limited, p.fallback_endpoint, p.max_live, p.monthly_usd, now(), o.id],
        )?;
        audit(c, &o.id, None, &by, "pool.settings", &json!({ "fields": b.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() }))
    })?;
    let _ = code.wake_held(&o.id);
    Ok(Json(pool_json(&code, &pool_or_404(&code, &o)?, &caller)?))
}

/// `DELETE …/bots/pool`: the host stops the proxy and deletes every sign-in; then the rows go.
async fn remove(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<StatusCode> {
    let o = org_of(&code, &caller, &owner, true)?;
    let p = pool_or_404(&code, &o)?;
    code.db.sql().execute("UPDATE bot_pools SET state = 'removing', updated_at = ? WHERE owner_id = ?", params![now(), o.id])?;
    // Its machines first: their endpoints and forwards go (best effort), their streams close.
    let by_name = caller.identity().unwrap_or_default();
    for m in members_of(code.db.sql(), &o.id)? {
        if let Some(row) = machines::machine(code.db.sql(), &m.machine)?.filter(|r| r.owner_id == o.id && !r.revoked) {
            take_off(&code, &row, &by_name).await;
        }
    }
    code.agents.tunnels.close_owner(&code, &o.id, TunnelTarget::Pool, None, "the org's pool was removed");
    // A host that's gone took the sign-ins with it.
    if let Ok(host) = host_of(&code, &p) {
        host_command(&code, &host, &format!("remove_{}", o.id), &caller.identity().unwrap_or_default(), Command::PoolRemove {}).await?;
    }
    let by = code.bot_actor(&caller);
    let members = code.db.sql().write(|c| -> code_sql::Result<Vec<String>> {
        let at = now();
        let members: Vec<String> =
            c.query("SELECT DISTINCT member FROM pool_accounts WHERE owner_id = ? AND removed_at IS NULL AND member IS NOT NULL", [o.id.as_str()], |r| r.get(0))?;
        c.execute("UPDATE pool_accounts SET removed_at = ? WHERE owner_id = ? AND removed_at IS NULL", params![at, o.id])?;
        c.execute("DELETE FROM pool_signins WHERE owner_id = ?", [o.id.as_str()])?;
        c.execute("DELETE FROM pool_machines WHERE owner_id = ?", [o.id.as_str()])?;
        c.execute("DELETE FROM bot_pools WHERE owner_id = ?", [o.id.as_str()])?;
        audit(c, &o.id, None, &by, "pool.remove", &json!({}))?;
        Ok(members)
    })?;
    removed_notices(&code, &o, &caller, members);
    Ok(StatusCode::NO_CONTENT)
}

/// A deleted pool's notices (the automations' kept notices and the stream's `notice`): the org's
/// admins on the org's, and each member whose account was in it on their own, since their
/// sign-in went with it. Whoever deleted it isn't told.
fn removed_notices(code: &Code, o: &Owner, caller: &Caller, members: Vec<String>) {
    let by = caller.identity().map_or_else(|| "an admin".to_string(), |n| format!("@{n}"));
    let at = code_sql::now_ms().max(0) as u64;
    let title = format!("@{}'s pool was deleted", o.name);
    let org = agent_proto::automation::Notice {
        id: new_id("ntc"),
        title: title.clone(),
        body: format!("{by} deleted it, and every sign-in on it went with it. Bots that pay with the pool wait until an admin sets up another or picks another way to pay (Settings → Bots)."),
        level: agent_proto::automation::NoticeLevel::Warning,
        link: None,
        automation: None,
        run: None,
        about: None,
        at,
    };
    let mut told = vec![(o.id.clone(), org)];
    for m in members.into_iter().filter(|m| *m != code.bot_actor(caller)) {
        let body = format!("{by} deleted it, and your account's sign-in on it went with it. Add it again if the org makes a new one.");
        told.push((m, agent_proto::automation::Notice { id: new_id("ntc"), body, title: title.clone(), ..told[0].1.clone() }));
    }
    for (owner_id, notice) in told {
        if let Err(e) = crate::agents::automations::store::keep_notice(code.db.sql(), &owner_id, &notice) {
            tracing::warn!(error = %e, "a deleted pool's notice wasn't kept");
        }
        let _ = code.agents.hub(&owner_id).events.send(Arc::new(agent_proto::StreamEvent::Notice { notice }));
    }
}

// ── sign-ins ──

struct SigninRow {
    id: String,
    started_by: String,
    member: Option<String>,
    provider: String,
    proxy_state: String,
    url: String,
    status: String,
    error: Option<String>,
    account_id: Option<String>,
    expires_at: i64,
}

fn signin_of(code: &Code, o: &Owner, caller: &Caller, id: &str) -> Result<SigninRow> {
    let row = code
        .db
        .sql()
        .query_row(
            "SELECT id, started_by, member, provider, proxy_state, url, status, error, account_id, expires_at FROM pool_signins WHERE owner_id = ? AND id = ?",
            params![o.id, id],
            |r| {
                Ok(SigninRow {
                    id: r.get(0)?,
                    started_by: r.get(1)?,
                    member: r.get(2)?,
                    provider: r.get(3)?,
                    proxy_state: r.get(4)?,
                    url: r.get(5)?,
                    status: r.get(6)?,
                    error: r.get(7)?,
                    account_id: r.get(8)?,
                    expires_at: r.get(9)?,
                })
            },
        )
        .optional()?;
    // Only whoever started it sees it.
    row.filter(|s| s.started_by == code.bot_actor(caller)).ok_or_else(|| Error::NotFound(format!("sign-in {id}")))
}

fn signin_json(code: &Code, o: &Owner, s: &SigninRow) -> Result<Value> {
    let account = match &s.account_id {
        Some(a) => account_of(code.db.sql(), &o.id, a).ok().map(|a| account_json(code, &a)),
        None => None,
    };
    let (state, error) = match s.status.as_str() {
        "wait" if now() > s.expires_at => ("error", Some("The sign-in took over 5 minutes: start again.".to_string())),
        st => (st, s.error.clone()),
    };
    Ok(json!({ "id": s.id, "provider": s.provider, "url": s.url, "state": state, "error": error, "account": account, "expires_at": s.expires_at }))
}

/// `POST …/bots/pool/signins {provider}`: a member adds their own account (an admin adds the
/// org's when the pool takes only the org's).
async fn signin_start(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let o = org_of(&code, &caller, &owner, false)?;
    let p = pool_or_404(&code, &o)?;
    let provider = b["provider"].as_str().unwrap_or_default().to_string();
    if !pool_limits::PROVIDERS.contains(&provider.as_str()) {
        return Err(Error::Coded(400, "provider", format!("The pool takes accounts of {}.", pool_limits::PROVIDERS.join(", "))));
    }
    let member = match p.join_policy.as_str() {
        "org_accounts" if Code::manages(&caller, &o.id) => None,
        "org_accounts" => return Err(Error::Coded(403, "join_policy", format!("{}'s pool takes only the org's own accounts, which its admins add.", o.name))),
        _ => match person(&code, &caller) {
            Some(p) => Some(p),
            None => return Err(Error::Coded(403, "join_policy", "A member adds their own account: sign in as them.".into())),
        },
    };
    let host = host_of(&code, &p)?;
    let by = caller.identity().unwrap_or_default();
    let started = match host_command(&code, &host, &format!("signin_{}", o.id), &by, Command::PoolSigninStart { provider: provider.clone() }).await? {
        Reply::PoolSignin(s) => s,
        _ => return Err(Error::Unprocessable("the pool's machine didn't answer with a sign-in link".into())),
    };
    let id = new_id("psi");
    let at = now();
    code.db.sql().execute(
        "INSERT INTO pool_signins (id, owner_id, started_by, member, provider, proxy_state, url, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![id, o.id, code.bot_actor(&caller), member, provider, started.state, started.url, at + pool_limits::SIGNIN_TTL_S, at],
    )?;
    let s = signin_of(&code, &o, &caller, &id)?;
    Ok((StatusCode::CREATED, Json(signin_json(&code, &o, &s)?)))
}

/// Asks the host how the sign-in is going; once it's `ok`, the account's row (and its default
/// switch, order and cap on the host).
async fn signin_poll(code: &Code, o: &Owner, p: &PoolRow, s: &SigninRow, by: &str) -> Result<()> {
    if s.status != "wait" || now() > s.expires_at {
        return Ok(());
    }
    let host = host_of(code, p)?;
    let status = match host_command(code, &host, &format!("signin_status_{}", s.id), by, Command::PoolSigninStatus { state: s.proxy_state.clone() }).await? {
        Reply::PoolSigninStatus(st) => st,
        _ => return Err(Error::Unprocessable("the pool's machine didn't say how the sign-in went".into())),
    };
    match status.state {
        agent_proto::PoolSigninState::Wait => Ok(()),
        agent_proto::PoolSigninState::Error => {
            code.db.sql().execute("UPDATE pool_signins SET status = 'error', error = ? WHERE id = ? AND status = 'wait'", params![status.error, s.id])?;
            Ok(())
        }
        agent_proto::PoolSigninState::Ok => {
            let Some(name) = status.account else {
                code.db.sql().execute("UPDATE pool_signins SET status = 'error', error = ? WHERE id = ?", params!["The proxy signed in but named no account: start again.", s.id])?;
                return Ok(());
            };
            let member_name = s.member.as_deref().map_or_else(|| o.name.clone(), |m| code.owner_name_of(m));
            let label = format!("{member_name}'s {}", provider_label(&s.provider));
            let at = now();
            let account = code.db.sql().write(|c| -> code_sql::Result<std::result::Result<String, String>> {
                let existing: Option<(String, Option<String>, Option<i64>)> =
                    c.query_row("SELECT id, member, removed_at FROM pool_accounts WHERE owner_id = ? AND proxy_name = ?", params![o.id, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
                let id = match existing {
                    // Signing in again to one's own account renews it.
                    Some((id, member, None)) if member == s.member => id,
                    Some((_, _, None)) => return Ok(Err("That account is in the pool already, as someone else's.".into())),
                    Some((id, _, Some(_))) => {
                        c.execute(
                            "UPDATE pool_accounts SET member = ?, added_by = ?, provider = ?, label = ?, enabled = 1, priority = 0, weight = 1, cap_percent = ?, health = '{}', removed_at = NULL, created_at = ? WHERE id = ?",
                            params![s.member, s.started_by, s.provider, label, pool_limits::CAP_PERCENT as i64, at, id],
                        )?;
                        id
                    }
                    None => {
                        let id = new_id("pac");
                        c.execute(
                            "INSERT INTO pool_accounts (id, owner_id, member, added_by, provider, label, proxy_name, cap_percent, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                            params![id, o.id, s.member, s.started_by, s.provider, label, name, pool_limits::CAP_PERCENT as i64, at],
                        )?;
                        id
                    }
                };
                c.execute("UPDATE pool_signins SET status = 'ok', account_id = ? WHERE id = ?", params![id, s.id])?;
                audit(c, &o.id, None, &s.started_by, "pool.account.add", &json!({ "account": id, "provider": s.provider }))?;
                Ok(Ok(id))
            })?;
            match account {
                Ok(id) => {
                    let a = account_of(code.db.sql(), &o.id, &id)?;
                    host_command(code, &host, &format!("account_set_{id}"), by, Command::PoolAccountSet { account: a.proxy_name.clone(), settings: a.settings() }).await?;
                }
                Err(text) => {
                    code.db.sql().execute("UPDATE pool_signins SET status = 'error', error = ? WHERE id = ?", params![text, s.id])?;
                }
            }
            Ok(())
        }
    }
}

fn provider_label(provider: &str) -> &str {
    match provider {
        "claude" => "Claude",
        "codex" => "ChatGPT",
        "antigravity" => "Antigravity",
        p => p,
    }
}

/// `GET …/bots/pool/signins/{id}`.
async fn signin_show(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, false)?;
    let p = pool_or_404(&code, &o)?;
    let s = signin_of(&code, &o, &caller, &id)?;
    signin_poll(&code, &o, &p, &s, &caller.identity().unwrap_or_default()).await?;
    Ok(Json(signin_json(&code, &o, &signin_of(&code, &o, &caller, &id)?)?))
}

/// `POST …/bots/pool/signins/{id}/finish {sealed}`: the pasted address, sealed in the browser to
/// the host for this sign-in, passed on as it came.
async fn signin_finish(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, false)?;
    let p = pool_or_404(&code, &o)?;
    let s = signin_of(&code, &o, &caller, &id)?;
    let sealed: SealedSecret = serde_json::from_value(b["sealed"].clone()).map_err(|_| Error::Coded(400, "bad_box", "sealed is the pasted address sealed to the pool's machine.".into()))?;
    sealed.check().map_err(|m| Error::Coded(400, "bad_box", m))?;
    if now() > s.expires_at {
        return Err(Error::Coded(410, "expired", "The sign-in took over 5 minutes: start again.".into()));
    }
    if s.status != "wait" {
        return Err(Error::Coded(409, "finished", "This sign-in has finished already.".into()));
    }
    let host = host_of(&code, &p)?;
    let by = caller.identity().unwrap_or_default();
    let cmd = Command::PoolSigninFinish { signin: s.id.clone(), state: s.proxy_state.clone(), sealed };
    match host_command(&code, &host, &format!("signin_finish_{}", s.id), &by, cmd).await {
        Err(Error::Coded(400, _, m)) => return Err(Error::Coded(400, "bad_box", m)),
        r => {
            r?;
        }
    }
    // The proxy may take a moment to save it: one look now, then the card polls.
    signin_poll(&code, &o, &p, &s, &by).await?;
    Ok(Json(signin_json(&code, &o, &signin_of(&code, &o, &caller, &id)?)?))
}

/// `DELETE …/bots/pool/signins/{id}`.
async fn signin_cancel(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<StatusCode> {
    let o = org_of(&code, &caller, &owner, false)?;
    let s = signin_of(&code, &o, &caller, &id)?;
    if s.status == "wait"
        && let Some(p) = pool_of(code.db.sql(), &o.id)?
        && let Ok(host) = host_of(&code, &p)
    {
        // A host that's away forgets it on its own after five minutes.
        let _ = host_command(&code, &host, &format!("signin_cancel_{}", s.id), &caller.identity().unwrap_or_default(), Command::PoolSigninCancel { state: s.proxy_state.clone() }).await;
    }
    code.db.sql().execute("DELETE FROM pool_signins WHERE id = ?", [s.id.as_str()])?;
    Ok(StatusCode::NO_CONTENT)
}

// ── accounts ──

/// Whether `caller` is the account's own (its member; for the org's own accounts, an admin).
fn owns_account(code: &Code, caller: &Caller, org_id: &str, a: &AccountRow) -> bool {
    match &a.member {
        Some(m) => person(code, caller).as_deref() == Some(m.as_str()),
        None => Code::manages(caller, org_id),
    }
}

/// `PATCH …/bots/pool/accounts/{id}`: its member's `enabled`, `label`, `cap_percent`; an admin's
/// `priority`, `weight`, `enabled`. The host gets the account's whole settings first.
async fn account_edit(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, false)?;
    let p = pool_or_404(&code, &o)?;
    let mut a = account_of(code.db.sql(), &o.id, &id)?;
    let mine = owns_account(&code, &caller, &o.id, &a);
    let admin = Code::manages(&caller, &o.id);
    if !mine && !admin {
        return Err(Error::NotFound(format!("pool account {id}")));
    }
    let not_yours = |k: &str| Error::Forbidden(format!("{k} is the account's member's to set"));
    let not_admin = |k: &str| Error::Forbidden(format!("{k} is for the org's admins to set"));
    if let Some(v) = b.get("enabled") {
        a.enabled = v.as_bool().ok_or_else(|| Error::Invalid("enabled is true or false".into()))?;
    }
    if let Some(v) = b.get("label") {
        if !mine {
            return Err(not_yours("label"));
        }
        let l = v.as_str().map(str::trim).filter(|l| !l.is_empty() && l.chars().count() <= 64 && !l.chars().any(char::is_control));
        a.label = l.ok_or_else(|| Error::Invalid("a label is 1 to 64 characters on one line".into()))?.to_string();
    }
    if let Some(v) = b.get("cap_percent") {
        if !mine {
            return Err(not_yours("cap_percent"));
        }
        a.cap_percent = v.as_i64().filter(|n| (1..=100).contains(n)).ok_or_else(|| Error::Invalid("cap_percent is 1 to 100".into()))?;
    }
    if let Some(v) = b.get("priority") {
        if !admin {
            return Err(not_admin("priority"));
        }
        a.priority = v.as_i64().filter(|n| (-1000..=1000).contains(n)).ok_or_else(|| Error::Invalid("priority is -1000 to 1000".into()))?;
    }
    if let Some(v) = b.get("weight") {
        if !admin {
            return Err(not_admin("weight"));
        }
        a.weight = v.as_i64().filter(|n| (1..=1000).contains(n)).ok_or_else(|| Error::Invalid("weight is 1 to 1000".into()))?;
    }
    let to_host = ["enabled", "cap_percent", "priority", "weight"].iter().any(|k| b.get(*k).is_some());
    if to_host {
        let host = host_of(&code, &p)?;
        host_command(&code, &host, &format!("account_set_{}", a.id), &caller.identity().unwrap_or_default(), Command::PoolAccountSet { account: a.proxy_name.clone(), settings: a.settings() })
            .await?;
    }
    let by = code.bot_actor(&caller);
    code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute(
            "UPDATE pool_accounts SET enabled = ?, label = ?, cap_percent = ?, priority = ?, weight = ? WHERE id = ?",
            params![a.enabled as i64, a.label, a.cap_percent, a.priority, a.weight, a.id],
        )?;
        audit(c, &o.id, None, &by, "pool.account.edit", &json!({ "account": a.id, "fields": b.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() }))
    })?;
    if a.enabled {
        let _ = code.wake_held(&o.id);
    }
    Ok(Json(account_json(&code, &account_of(code.db.sql(), &o.id, &id)?)))
}

/// `DELETE …/bots/pool/accounts/{id}`: the host deletes its sign-in.
async fn account_remove(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<StatusCode> {
    let o = org_of(&code, &caller, &owner, false)?;
    let p = pool_or_404(&code, &o)?;
    let a = account_of(code.db.sql(), &o.id, &id)?;
    if !owns_account(&code, &caller, &o.id, &a) && !Code::manages(&caller, &o.id) {
        return Err(Error::NotFound(format!("pool account {id}")));
    }
    let host = host_of(&code, &p)?;
    host_command(&code, &host, &format!("account_remove_{}", a.id), &caller.identity().unwrap_or_default(), Command::PoolAccountRemove { account: a.proxy_name.clone() }).await?;
    let by = code.bot_actor(&caller);
    code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute("UPDATE pool_accounts SET removed_at = ? WHERE id = ? AND removed_at IS NULL", params![now(), a.id])?;
        audit(c, &o.id, None, &by, "pool.account.remove", &json!({ "account": a.id }))
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// ── machines on the pool (§6.3) ──

/// A machine that reaches the pool through the relay.
pub(crate) struct MemberRow {
    pub machine: String,
    pub client: Option<String>,
    pub providers: Vec<String>,
    pub joined_at: i64,
    pub error: Option<String>,
}

/// The machines an admin put on the pool (`member`), oldest first.
pub(crate) fn members_of(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<MemberRow>> {
    db.query(
        "SELECT machine_id, client, providers, joined_at, error FROM pool_machines WHERE owner_id = ? AND kind = 'member' ORDER BY joined_at, machine_id",
        [owner_id],
        |r| Ok(MemberRow { machine: r.get(0)?, client: r.get(1)?, providers: super::json_list(&r.get::<_, String>(2)?), joined_at: r.get(3)?, error: r.get(4)? }),
    )
}

fn member_of(db: &code_sql::Db, owner_id: &str, machine: &str) -> code_sql::Result<Option<MemberRow>> {
    Ok(members_of(db, owner_id)?.into_iter().find(|m| m.machine == machine))
}

/// Whether `machine` holds a client key of the pool `p` now: an admin put it on the pool (and the
/// pool takes machines), or a pool turn gave it one as a bot home. Read every time a stream opens.
pub(crate) fn holds_client(code: &Code, p: &PoolRow, machine: &str) -> code_sql::Result<bool> {
    let kinds: Vec<String> =
        code.db.sql().query("SELECT kind FROM pool_machines WHERE owner_id = ? AND machine_id = ? AND client IS NOT NULL", params![p.owner_id, machine], |r| r.get(0))?;
    Ok(kinds.iter().any(|k| k == "home" || (k == "member" && p.pool_for == "bots_and_members")))
}

/// The host's client id for a machine on the pool (a bot home's is its machine id).
fn member_client(machine: &str) -> String {
    format!("machine:{machine}")
}

/// A machine's row on the pool, as a join or a leave left it.
struct Joined<'a> {
    client: Option<&'a str>,
    providers: &'a [String],
    port: Option<u16>,
    error: Option<&'a str>,
}

fn save_member(code: &Code, owner_id: &str, machine: &str, by: &str, j: Joined<'_>) -> Result<()> {
    let Joined { client, providers, port, error } = j;
    code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute(
            "INSERT INTO pool_machines (owner_id, machine_id, kind, client, providers, port, joined_by, joined_at, error) VALUES (?, ?, 'member', ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (owner_id, machine_id, kind) DO UPDATE SET client = excluded.client, providers = excluded.providers, port = excluded.port, \
             joined_by = excluded.joined_by, joined_at = excluded.joined_at, error = excluded.error",
            params![owner_id, machine, client, json!(providers).to_string(), port.map(i64::from), by, now(), error],
        )?;
        audit(c, owner_id, None, by, if error.is_some() { "pool.machine.failed" } else { "pool.machine.join" }, &json!({ "machine": machine }))
    })?;
    Ok(())
}

/// A machine's or the host's refusal, as an answer (`who` says which).
fn refused(who: &str, reply: Reply) -> Error {
    let (code_, message) = match reply {
        Reply::Error(e) => (e.code, e.message),
        _ => (ErrorCode::Internal, "it answered something else".into()),
    };
    let why = format!("{who}: {message}");
    match code_ {
        ErrorCode::Invalid => Error::Invalid(why),
        ErrorCode::NotFound | ErrorCode::Conflict | ErrorCode::KeyGone => Error::Conflict(why),
        ErrorCode::MachineOffline | ErrorCode::Timeout => unreachable(why),
        ErrorCode::Provider | ErrorCode::Internal => Error::Unprocessable(why),
    }
}

/// Takes a machine off the pool on its side: the endpoint and the forward go. Best effort: a
/// machine that's away keeps them, and its key is revoked on the host anyway.
async fn take_off(code: &Code, m: &MachineRow, by: &str) {
    let suffix = crate::agents::api::random_hex(6);
    for (what, cmd) in [
        ("endpoint", Command::EndpointRemove { endpoint: tunnel_limits::POOL_FORWARD.into() }),
        ("forward", Command::ForwardClose { forward: tunnel_limits::POOL_FORWARD.into() }),
    ] {
        match code.machine_command(m, format!("pool_off_{what}_{}_{suffix}", m.id), by.to_string(), cmd, None).await {
            Reply::Ok => {}
            Reply::Error(e) if e.code == ErrorCode::NotFound => {}
            other => tracing::info!(machine = %m.id, reply = ?other, "a machine leaving the pool didn't remove its {what}"),
        }
    }
}

/// `POST …/bots/pool/machines {machine, providers?}`: the machine on the pool (§6.3).
async fn machine_join(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, true)?;
    let p = pool_or_404(&code, &o)?;
    if p.pool_for != "bots_and_members" {
        return Err(Error::Coded(409, "pool_for", format!("{}'s pool serves its bots only: an admin lets machines use it in Settings → Bots → Pool.", o.name)));
    }
    if p.state == "removing" {
        return Err(Error::Coded(409, "no_pool", "The org's pool is being removed.".into()));
    }
    let id = b["machine"].as_str().unwrap_or_default();
    let m = match machines::machine(code.db.sql(), id)? {
        Some(m) if m.owner_id == o.id && !m.revoked => m,
        _ => return Err(Error::NotFound(format!("machine {id} of {} (the pool reaches only the org's own machines)", o.name))),
    };
    let host = host_of(&code, &p)?;
    if m.id == host.id {
        return Err(Error::Coded(400, "pool_host", format!("{} hosts the pool: its own bots reach it there.", m.name)));
    }
    let Some(seal_key) = m.info.as_ref().and_then(|i| i.seal_key.clone()) else {
        return Err(Error::Conflict(format!("{} hasn't connected with a roll that seals keys yet: update roll there and start it", m.name)));
    };
    let has: Vec<String> = m.info.as_ref().map(|i| i.providers.iter().map(|p| p.id.0.clone()).collect()).unwrap_or_default();
    let providers: Vec<String> = match b.get("providers") {
        None | Some(Value::Null) => has.iter().filter(|p| ["claude", "codex"].contains(&p.as_str())).cloned().collect(),
        Some(Value::Array(l)) => l.iter().map(|p| p.as_str().map(str::to_string).ok_or_else(|| Error::Invalid("providers is a list of provider ids".into()))).collect::<Result<_>>()?,
        Some(_) => return Err(Error::Invalid("providers is a list of provider ids".into())),
    };
    if let Some(p) = providers.iter().find(|p| !has.contains(p)) {
        return Err(Error::Invalid(format!("{} has no {p}", m.name)));
    }
    if providers.is_empty() {
        return Err(Error::Conflict(format!("{} has neither Claude Code nor Codex to send through the pool", m.name)));
    }
    let by = crate::agents::api::sender(&caller);
    let suffix = crate::agents::api::random_hex(6);
    let earlier = member_of(code.db.sql(), &o.id, &m.id)?;
    let fail = |e: Error| -> Error {
        let text = e.to_string();
        let kept = earlier.as_ref().and_then(|r| r.client.as_deref());
        if let Err(w) = save_member(&code, &o.id, &m.id, &by, Joined { client: kept, providers: &providers, port: None, error: Some(&text) }) {
            tracing::warn!(machine = %m.id, error = %w, "recording a failed join to the pool");
        }
        e
    };
    // 1. The machine's forwarded port.
    let forward = Command::ForwardListen { forward: tunnel_limits::POOL_FORWARD.into(), target: TunnelTarget::Pool, endpoint: Some(tunnel_limits::POOL_FORWARD.into()) };
    let port = match code.machine_command(&m, format!("pool_fwd_{}_{suffix}", m.id), by.clone(), forward, None).await {
        Reply::Forward(f) => f.port,
        other => return Err(fail(refused(&m.name, other))),
    };
    // 2. Its own client key, sealed by the host straight to it as the endpoint's key.
    let client = member_client(&m.id);
    let cmd = Command::PoolClient { client: client.clone(), seal_key, endpoint: Some(tunnel_limits::POOL_FORWARD.into()) };
    let issued = match host_command(&code, &host, &format!("client_m_{}", m.id), &by, cmd).await {
        Ok(Reply::PoolClient(k)) => k,
        Ok(_) => return Err(fail(Error::Unprocessable("the pool's machine didn't hand out a key".into()))),
        Err(e) => {
            take_off(&code, &m, &by).await;
            return Err(fail(e));
        }
    };
    // 3. The endpoint at the forwarded port.
    let spec = EndpointSpec {
        id: tunnel_limits::POOL_FORWARD.into(),
        name: format!("{}'s pool", o.name),
        kind: EndpointKind::Cliproxy,
        base_url: format!("http://127.0.0.1:{port}"),
        providers: providers.iter().map(|p| ProviderId(p.clone())).collect(),
        url_env: None,
        key_env: None,
        key_ref: None,
        fallback: false,
    };
    let set = code.machine_command(&m, format!("pool_ep_{}_{suffix}", m.id), by.clone(), Command::EndpointSet { endpoint: spec, key: KeyChange::Set { sealed: issued.sealed } }, None).await;
    if !matches!(set, Reply::Ok) {
        // Nobody holds the key: take it back.
        let _ = host_command(&code, &host, &format!("unclient_m_{}", m.id), &by, Command::PoolClientRevoke { client: client.clone() }).await;
        take_off(&code, &m, &by).await;
        return Err(fail(refused(&m.name, set)));
    }
    save_member(&code, &o.id, &m.id, &by, Joined { client: Some(&client), providers: &providers, port: Some(port), error: None })?;
    Ok(Json(pool_json(&code, &pool_or_404(&code, &o)?, &caller)?))
}

/// `DELETE …/bots/pool/machines/{machine}`: off the pool; its key revoked on the host, its streams closed.
async fn machine_leave(State(code): S, caller: Caller, Path((owner, machine)): Path<(String, String)>) -> Result<Json<Value>> {
    let o = org_of(&code, &caller, &owner, true)?;
    let p = pool_or_404(&code, &o)?;
    let Some(row) = member_of(code.db.sql(), &o.id, &machine)? else { return Err(Error::NotFound(format!("machine {machine} on the pool"))) };
    let by = crate::agents::api::sender(&caller);
    if let Some(m) = machines::machine(code.db.sql(), &machine)?.filter(|m| m.owner_id == o.id && !m.revoked) {
        take_off(&code, &m, &by).await;
    }
    // The key is revoked on the host: that has to happen (a key that still works is a key someone has).
    if let Some(client) = &row.client
        && let Ok(host) = host_of(&code, &p)
    {
        match host_command(&code, &host, &format!("unclient_m_{machine}"), &by, Command::PoolClientRevoke { client: client.clone() }).await {
            Ok(_) | Err(Error::Coded(409, "pool_not_set_up", _)) => {}
            Err(e) => {
                let text = format!("revoking its key on the pool's machine: {e}");
                save_member(&code, &o.id, &machine, &by, Joined { client: Some(client), providers: &row.providers, port: None, error: Some(&text) })?;
                return Err(e);
            }
        }
    }
    code.agents.tunnels.close_owner(&code, &o.id, TunnelTarget::Pool, Some(&machine), "the machine left the pool");
    code.db.sql().write(|c| -> code_sql::Result<()> {
        c.execute("DELETE FROM pool_machines WHERE owner_id = ? AND machine_id = ? AND kind = 'member'", params![o.id, machine])?;
        audit(c, &o.id, None, &by, "pool.machine.leave", &json!({ "machine": machine }))
    })?;
    Ok(Json(pool_json(&code, &pool_or_404(&code, &o)?, &caller)?))
}

/// A pool turn on a home that isn't the host of a sandbox's pool: the home forwards a port to it
/// over the relay (kept as a `home` of the pool first, so its streams are let through), its
/// address for the session.
async fn forward_home(code: &Code, owner_id: &str, turn: &str, home: &MachineRow) -> std::result::Result<String, String> {
    code.db
        .sql()
        .execute(
            "INSERT INTO pool_machines (owner_id, machine_id, kind, client, joined_by, joined_at) VALUES (?, ?, 'home', ?, ?, ?) \
             ON CONFLICT (owner_id, machine_id, kind) DO UPDATE SET client = excluded.client",
            params![owner_id, home.id, home.id, super::OPERATOR, now()],
        )
        .map_err(|e| e.to_string())?;
    let cmd = Command::ForwardListen { forward: tunnel_limits::POOL_FORWARD.into(), target: TunnelTarget::Pool, endpoint: None };
    match code.machine_command(home, format!("pool_fwd_{turn}"), super::OPERATOR.into(), cmd, None).await {
        Reply::Forward(f) => Ok(f.url()),
        Reply::Error(e) if e.code == ErrorCode::Invalid => Err(format!("{} can't reach the org's pool on its sandbox: {} (update roll there)", home.name, e.message)),
        Reply::Error(e) => Err(format!("{} couldn't forward a port to the org's pool: {}", home.name, e.message)),
        _ => Err(format!("{} didn't say which port it forwards to the org's pool.", home.name)),
    }
}

// ── a turn on the pool (§6.6, 10 to 12) ──

/// What a pool turn does once its home is known.
pub(crate) enum OnPool {
    Run(BotPool),
    /// Every account is limited and the pool falls back to this key.
    Fallback(String),
    Hold { reason: &'static str, text: String, after: Duration },
}

fn hold(reason: &'static str, text: String, after: Duration) -> Result<OnPool> {
    Ok(OnPool::Hold { reason, text, after })
}

/// A pool turn on `home`: the host's status now (leavers' accounts deleted first), then the
/// checks (unreachable, limited, busy), then a client key sealed to the home for this turn.
pub(crate) async fn dispatch(code: &Code, pool_owner: &str, turn: &str, home: &MachineRow) -> Result<OnPool> {
    let retry = Duration::from_secs(30);
    let Some(p) = pool_of(code.db.sql(), pool_owner)? else {
        return hold("no_pool", format!("{} has no pool any more. An admin can choose another way to pay in Settings → Bots.", code.owner_name_of(pool_owner)), retry);
    };
    if p.state == "removing" {
        return hold("no_pool", "The org's pool is being removed.".into(), retry);
    }
    let host = match host_of(code, &p) {
        Ok(h) => h,
        Err(e) => return hold("pool_unreachable", e.to_string(), Duration::from_secs(600)),
    };
    let status = match refresh(code, &p, super::OPERATOR).await {
        Ok(s) if s.running => s,
        Ok(s) => return hold("pool_unreachable", format!("The org's pool isn't running on {}: {}", host.name, s.error.unwrap_or_default()), retry),
        Err(e) => return hold("pool_unreachable", e.to_string(), retry),
    };
    if let Err(e) = drop_leavers(code, &p).await {
        return hold("pool_unreachable", e.to_string(), retry);
    }
    let accounts = accounts_of(code.db.sql(), &p.owner_id)?;
    let serving = accounts.iter().filter(|a| a.state().serves()).count() as i64;
    if serving == 0 {
        if p.when_limited == "fallback"
            && let Some(e) = &p.fallback_endpoint
        {
            return Ok(OnPool::Fallback(e.clone()));
        }
        let now = now();
        let next = accounts.iter().flat_map(|a| a.health["windows"].as_array().cloned().unwrap_or_default()).filter_map(|w| w["resets_at"].as_i64()).filter(|r| *r > now).min();
        let after = next.map_or(Duration::from_secs(600), |r| Duration::from_secs(((r - now).clamp(30, 3600)) as u64));
        let text = if accounts.is_empty() {
            "The org's pool has no accounts yet: members add theirs in Settings → Bots → Pool.".to_string()
        } else {
            "Every account in the org's pool is limited or off. The turn starts when one is back.".to_string()
        };
        return hold("pool_limited", text, after);
    }
    let limit = p.max_live.unwrap_or(2 * serving);
    if live_turns(code, &p.owner_id, Some(turn))? >= limit {
        return hold("pool_busy", format!("The org's pool is running {limit} turns, as many as it takes at once."), retry);
    }
    let base_url = if home.id == host.id {
        status.local_url.clone()
    } else {
        match status.url.clone() {
            Some(u) => u,
            // A sandbox host never has one: sandboxes share no network, and the proxy is never
            // put on a public address (a relay-forwarded port is §13's slice 9b).
            // A sandbox's: the home reaches it through a port the relay forwards (§6.3).
            None if host.sandbox.is_some() => match forward_home(code, p.owner_id.as_str(), turn, home).await {
                Ok(url) => url,
                Err(text) => return hold("pool_unreachable", text, retry),
            },
            None => return hold("pool_unreachable", format!("The org's pool is reachable only on {} itself: its [pool] url isn't set.", host.name), Duration::from_secs(600)),
        }
    };
    let Some(seal_key) = home.info.as_ref().and_then(|i| i.seal_key.clone()) else {
        return hold("pool_unreachable", format!("{} hasn't connected with a roll that seals keys yet.", home.name), retry);
    };
    let issued = match host_command(code, &host, &format!("client_{turn}"), super::OPERATOR, Command::PoolClient { client: home.id.clone(), seal_key, endpoint: None }).await {
        Ok(Reply::PoolClient(k)) => k,
        Ok(_) => return hold("pool_unreachable", "The pool's machine didn't hand out a key.".into(), retry),
        Err(e) => return hold("pool_unreachable", e.to_string(), retry),
    };
    Ok(OnPool::Run(BotPool { base_url, client: issued.client, sealed: issued.sealed }))
}

/// Seats' accounts per member (§6.7): `member → [{id, state}]`.
pub(crate) fn seat_accounts(code: &Code, owner_id: &str) -> Result<std::collections::BTreeMap<String, Vec<Value>>> {
    let mut out: std::collections::BTreeMap<String, Vec<Value>> = std::collections::BTreeMap::new();
    for a in accounts_of(code.db.sql(), owner_id)? {
        if let Some(m) = &a.member {
            out.entry(m.clone()).or_default().push(json!({ "id": a.id, "state": a.state() }));
        }
    }
    Ok(out)
}

/// The pool's fallback key's spend cap, when a turn falls back (§6.3, `monthly_usd`).
pub(crate) fn fallback_cap(c: &code_sql::Conn<'_>, owner_id: &str) -> code_sql::Result<Option<f64>> {
    Ok(c.query_row("SELECT monthly_usd FROM bot_pools WHERE owner_id = ?", [owner_id], |r| r.get::<_, Option<f64>>(0)).optional()?.flatten())
}
