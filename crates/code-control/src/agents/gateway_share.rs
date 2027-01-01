//! A person's model gateway used in an org they run (docs/code/gateway.md, "In an organization"):
//! the org's bots and sandboxes run on the accounts the person connected to their own, with
//! nothing signed in again and no second gateway.
//!
//! - **Whose.** One share per org (`agent_gateway_shares`), made by the person for an org they run.
//!   [`serving`] is the gateway an owner's work runs on now: its own, else the one shared with it
//!   while the share stands ([`stands`]: the person still runs the org and the org has none of its
//!   own), read on every use and never cached.
//! - **What's shared.** Keys, never sign-ins: the accounts stay on the person's gateway machine.
//!   The org's people see which providers it has, and no account's email.
//! - **How it's reached.** At the gateway's own address ([`public`](super::public)), because the
//!   person's machine and the org's may be linked to different nodes. A share's key
//!   (`agent_gateway_keys.org_id`) is taken there only while its share stands, whether the address
//!   is on for the person's own keys or not. The host seals it straight to the machine using it.
//! - **Across nodes.** What the host does for a share ([`on_host`]) runs where the host's link is
//!   (`agents:<the person>`), and what the org's machines do ([`settle`]) where theirs are.
//! - **Limits.** Everyone but the person runs under the members' limits of their gateway
//!   (`bots::gateway::limited_asker`); the org's sandboxes count together as one member.
//! - **Ending it** ([`end`]): either side, or by itself once it can't stand. Every key of the share
//!   is refused at once and revoked on the host, now or as it next connects, and the org's machines
//!   forget the endpoint the same way.

use super::api::{manageable, sender};
use super::gateway::{self, RELAY, no_plan};
use super::store::{self, MachineRow};
use crate::api::Body;
use crate::model::OwnerKind;
use crate::{Caller, Code, Error, Result};
use agent_proto::{AccountState, Command, EndpointKind, EndpointSpec, ErrorCode, GatewayInfo, GatewayPlan, IssuedClient, KeyChange, KeyLimits, KeyState, Reply, ReplyError, gateway_limits};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use code_sql::{Conn, OptionalExtension, params};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

pub const SCHEMA: &str = r#"
-- A person's gateway used in an org they run: one per org.
CREATE TABLE IF NOT EXISTS agent_gateway_shares (
    org_id TEXT PRIMARY KEY,
    -- The person's roll code owner, whose gateway it is.
    from_id TEXT NOT NULL,
    -- 1: the org's sandboxes use it too, as they connect.
    sandboxes INTEGER NOT NULL,
    -- Unix ms.
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_gateway_shares_from ON agent_gateway_shares (from_id);
-- The org's machines on it. Only the client's id: the machine keeps the key, sealed to it.
CREATE TABLE IF NOT EXISTS agent_gateway_share_machines (
    machine_id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    from_id TEXT NOT NULL,
    -- '' until it has one.
    client_id TEXT NOT NULL,
    seal_key TEXT NOT NULL,
    -- Why joining last failed.
    error TEXT,
    -- Unix ms: a join is under way until then.
    joining_until INTEGER NOT NULL,
    -- 1: the share ended, and the machine forgets its endpoint as it next connects.
    ended INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS agent_gateway_share_machines_org ON agent_gateway_share_machines (org_id);
"#;

/// How long a join may take before another may try.
const JOINING_MS: i64 = 3 * 60_000;

/// The gateway an owner's work runs on now.
pub(crate) struct Serving {
    /// Whose it is.
    pub owner_id: String,
    pub plan: GatewayPlan,
    /// It's a person's, shared with this owner.
    pub shared: bool,
}

/// `owner_id`'s own gateway, else the one shared with it while that stands.
pub(crate) fn serving(code: &Code, owner_id: &str) -> Result<Option<Serving>> {
    let db = code.db.sql();
    if let Some(plan) = gateway::plan(db, owner_id)? {
        return Ok(Some(Serving { owner_id: owner_id.to_string(), plan, shared: false }));
    }
    let Some((from, _)) = share(db, owner_id)? else { return Ok(None) };
    if !runs(code, &from, owner_id)? {
        return Ok(None);
    }
    Ok(gateway::plan(db, &from)?.map(|plan| Serving { owner_id: from, plan, shared: true }))
}

/// Whether `org` uses `from`'s gateway now: what a share's key is asked on every request.
pub(super) fn stands(code: &Code, org: &str, from: &str) -> Result<bool> {
    Ok(serving(code, org)?.is_some_and(|s| s.shared && s.owner_id == from))
}

/// The org's share: whose gateway, and whether its sandboxes use it.
fn share(db: &code_sql::Db, org: &str) -> code_sql::Result<Option<(String, bool)>> {
    db.query_row("SELECT from_id, sandboxes FROM agent_gateway_shares WHERE org_id = ?", [org], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))).optional()
}

/// Whether `person` runs `org` now (roll's admin runs roll's own orgs).
pub(crate) fn runs(code: &Code, person: &str, org: &str) -> Result<bool> {
    Ok(code.bot_orgs_of_owner(person)?.get(org).is_some_and(|o| o.manages))
}

/// The gateway's address, which its plan has since it was first shared.
pub(crate) fn address(code: &Code, plan: &GatewayPlan) -> Option<String> {
    plan.public.as_ref().and_then(|p| code.gateway_url(&p.slug))
}

// ── across nodes ──

/// What another node asks of a gateway's machine.
#[derive(Serialize, Deserialize)]
struct Ask {
    machine: String,
    id: String,
    command: Command,
    /// It neither wakes the machine nor counts as its activity.
    quiet: bool,
}

fn offline(message: &str) -> Reply {
    Reply::Error(ReplyError { code: ErrorCode::MachineOffline, message: message.into() })
}

async fn run(code: &Code, host: &MachineRow, id: String, command: Command, quiet: bool) -> Reply {
    if quiet { code.agents.command_quiet(&host.id, id, RELAY.into(), command).await } else { code.machine_command(host, id, RELAY.into(), command, None).await }
}

/// `command` to `host`, a gateway's machine, from the node holding its link.
pub(crate) async fn on_host(code: &Code, host: &MachineRow, id: String, command: Command, quiet: bool) -> Reply {
    if code.cluster().is_none() || code.agents.online(&host.id) {
        return run(code, host, id, command, quiet).await;
    }
    let key = format!("{}{}", crate::cluster::AGENTS_KEY, host.owner_id);
    let Ok(body) = serde_json::to_vec(&Ask { machine: host.id.clone(), id, command, quiet }) else { return offline("the command couldn't be sent") };
    let answer = code.to_owner(&key, "gateway", body.into()).await;
    if !answer.status().is_success() {
        return offline("the model gateway's computer can't be reached now");
    }
    let bytes = axum::body::to_bytes(answer.into_body(), 32 << 20).await.unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| offline("the model gateway's computer didn't answer"))
}

/// [`on_host`]'s other end, on the node holding the link (`key`: `agents:<owner>`). Only what a
/// gateway is asked about its keys or as it's handed over, and only of that owner's machine. Boxed: [`on_host`] reaches
/// it through the cluster's dispatch, which would make its type name itself.
pub(crate) fn asked(code: Arc<Code>, key: String, body: Vec<u8>) -> BoxFuture<'static, Result<Reply>> {
    Box::pin(async move {
        let ask: Ask = serde_json::from_slice(&body).map_err(|e| Error::Invalid(format!("invalid gateway command: {e}")))?;
        let allowed = matches!(
            ask.command,
            Command::GatewayClientIssue { .. }
                | Command::GatewayClientRevoke { .. }
                | Command::GatewayClientLimits { .. }
                | Command::GatewayUsage { .. }
                // A person's gateway handed to the org whose machine it is (`gateway_handover.rs`).
                | Command::GatewayImport { .. }
                | Command::GatewayConfigure { .. }
                | Command::GatewayRemove {}
        );
        let owner = key.strip_prefix(crate::cluster::AGENTS_KEY).unwrap_or_default();
        let host = store::machine(code.db.sql(), &ask.machine)?.filter(|m| allowed && !m.revoked && m.owner_id == owner);
        let Some(host) = host else { return Err(Error::NotFound("the gateway's machine".into())) };
        Ok(run(&code, &host, ask.id, ask.command, ask.quiet).await)
    })
}

/// The org's machines catch up with its share, on the node holding their links.
pub(super) async fn kick(code: &Arc<Code>, org: &str) {
    if code.cluster().is_none() {
        return settle(code.clone(), org.to_string()).await;
    }
    let answer = code.to_owner(&format!("{}{org}", crate::cluster::AGENTS_KEY), "gateway_share", Default::default()).await;
    if !answer.status().is_success() {
        tracing::info!(org, status = %answer.status(), "an org's machines catch up with its model access as they next connect");
    }
}

// ── keys ──

/// Keeps a share's key: taken at the gateway's address while `org` uses it. `false` from a host
/// that sends no hash: nothing could revoke it.
pub(crate) fn remember(code: &Code, from: &str, org: &str, issued: &IssuedClient, by: &str) -> Result<bool> {
    code.db.sql().write(|c| {
        if !gateway::remember_on(c, from, issued, true, Some(by))? {
            return Ok(false);
        }
        c.execute("UPDATE agent_gateway_keys SET org_id = ? WHERE owner_id = ? AND client_id = ?", params![org, from, issued.client.id])?;
        Ok(true)
    })
}

fn revoke_client_on(c: &Conn<'_>, from: &str, client: &str) -> code_sql::Result<()> {
    c.execute("UPDATE agent_gateway_keys SET revoked_at = ?, revoke_pending = 1 WHERE owner_id = ? AND client_id = ? AND revoked_at IS NULL", params![code_sql::now_ms(), from, client])?;
    Ok(())
}

/// What the org's sandboxes may use: a member's limits, their daily budget counted across all of
/// them (every key `org` made).
fn sandbox_limits(plan: &GatewayPlan) -> KeyLimits {
    plan.member_limits.for_member()
}

/// The sandboxes' keys on `from`'s gateway take the limits they should have now, as the host last
/// reported them (beside the members' keys, `gateway_people::apply_member_limits`).
pub(super) async fn sync_limits(code: &Code, from: &str, host: &MachineRow, plan: &GatewayPlan) {
    let clients: Vec<String> = match code.db.sql().query("SELECT client_id FROM agent_gateway_share_machines WHERE from_id = ? AND ended = 0 AND client_id != ''", [from], |r| r.get(0)) {
        Ok(c) => c,
        Err(e) => return tracing::warn!(error = %e, "reading the machines of orgs a gateway is shared with"),
    };
    let wanted = sandbox_limits(plan);
    for known in reported(host).into_iter().flat_map(|g| &g.clients).filter(|c| clients.contains(&c.id) && c.limits != wanted) {
        let set = Command::GatewayClientLimits { client: known.id.clone(), name: None, limits: wanted.clone() };
        let id = format!("gw-share-limits-{}-{}", known.id, super::api::random_hex(6));
        if !matches!(on_host(code, host, id, set, false).await, Reply::Ok) {
            tracing::info!(client = %known.id, "a shared gateway's key takes its limits as the gateway's machine next connects");
        }
    }
}

// ── the org's machines ──

fn reported(host: &MachineRow) -> Option<&GatewayInfo> {
    host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_deref())
}

struct Joined {
    client: String,
    seal_key: String,
    ended: bool,
}

fn joined(db: &code_sql::Db, machine: &str) -> code_sql::Result<Option<Joined>> {
    db.query_row("SELECT client_id, seal_key, ended FROM agent_gateway_share_machines WHERE machine_id = ?", [machine], |r| {
        Ok(Joined { client: r.get(0)?, seal_key: r.get(1)?, ended: r.get::<_, i64>(2)? != 0 })
    })
    .optional()
}

/// A machine connected: it joins the gateway shared with its org, or forgets one that no longer
/// is. In the background, like `gateway::member_hello`.
pub(super) fn hello(code: &Arc<Code>, machine: &MachineRow) {
    let db = code.db.sql();
    let concerned = || -> code_sql::Result<bool> { Ok(joined(db, &machine.id)?.is_some() || (machine.sandbox.is_some() && share(db, &machine.owner_id)?.is_some())) };
    match concerned() {
        Ok(false) => {}
        Ok(true) => {
            let (code, id) = (code.clone(), machine.id.clone());
            tokio::spawn(async move { catch_up(&code, &id).await });
        }
        Err(e) => tracing::warn!(machine = %machine.id, error = %e, "reading the gateway shared with a machine's org"),
    }
}

/// Every connected machine of the org catches up with its share. Boxed as [`asked`] is.
pub(crate) fn settle(code: Arc<Code>, org: String) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        match store::machines(code.db.sql(), &org) {
            Ok(machines) => {
                // A gateway handed to it: the machines that stayed on it join as its own members.
                let own = gateway::plan(code.db.sql(), &org).ok().flatten();
                if let Some(p) = &own {
                    code.follow_gateway(&org, &p.host.0).await;
                }
                for m in machines.iter().filter(|m| !m.revoked && code.agents.online(&m.id)) {
                    catch_up(&code, &m.id).await;
                    if own.is_some() {
                        gateway::member_hello(&code, m);
                    }
                }
            }
            Err(e) => tracing::warn!(org, error = %e, "reading an org's machines for its model access"),
        }
    })
}

async fn catch_up(code: &Arc<Code>, machine: &str) {
    if let Err(e) = try_catch_up(code, machine).await {
        tracing::info!(machine, error = %e, "a machine catches up with its org's model access as it next connects");
    }
}

async fn try_catch_up(code: &Arc<Code>, machine: &str) -> Result<()> {
    let db = code.db.sql();
    // The row as its last hello left it (its seal key and providers).
    let Some(m) = store::machine(db, machine)?.filter(|m| !m.revoked) else { return Ok(()) };
    let wants = share(db, &m.owner_id)?;
    if let Some((from, _)) = &wants
        && !runs(code, from, &m.owner_id)?
    {
        // The person stopped running the org, and nothing said so.
        end_on_record(code, &m.owner_id, from, RELAY)?;
        code.send_gateway_revokes(from);
    }
    let now = joined(db, &m.id)?;
    match serving(code, &m.owner_id)?.filter(|s| s.shared && m.sandbox.is_some() && wants.is_some_and(|(_, sandboxes)| sandboxes)) {
        Some(s) => {
            let seal_key = m.info.as_ref().and_then(|i| i.seal_key.clone());
            if now.is_some_and(|j| !j.ended && !j.client.is_empty() && Some(&j.seal_key) == seal_key.as_ref()) {
                return Ok(());
            }
            join(code, &m, &s).await
        }
        None if now.is_some() => forget(code, &m).await,
        None => Ok(()),
    }
}

/// `m` uses the shared gateway: a key from its host, sealed to `m`, and the endpoint at its address.
async fn join(code: &Arc<Code>, m: &MachineRow, s: &Serving) -> Result<()> {
    let db = code.db.sql();
    let Some(seal_key) = m.info.as_ref().and_then(|i| i.seal_key.clone()) else { return Err(Error::Conflict("it hasn't connected with a roll that seals keys yet".into())) };
    let providers: Vec<_> = m.info.as_ref().map(|i| i.providers.iter().map(|p| p.id.clone()).collect()).unwrap_or_default();
    if providers.is_empty() {
        return Ok(());
    }
    let url = address(code, &s.plan).ok_or_else(|| Error::Conflict("the gateway has no address".into()))?;
    let host = store::machine(db, &s.plan.host.0)?.filter(|h| !h.revoked && h.owner_id == s.owner_id).ok_or_else(|| Error::Conflict("the gateway's machine is gone".into()))?;
    let at = code_sql::now_ms();
    // One join at a time: a hello and the share being made may both ask for it.
    let (mine, before) = db.write(|c| -> code_sql::Result<(bool, Option<String>)> {
        let before: Option<String> = c.query_row("SELECT client_id FROM agent_gateway_share_machines WHERE machine_id = ?", [&m.id], |r| r.get(0)).optional()?;
        let took = c.execute(
            "INSERT INTO agent_gateway_share_machines (machine_id, org_id, from_id, client_id, seal_key, joining_until) VALUES (?, ?, ?, '', '', ?) \
             ON CONFLICT (machine_id) DO UPDATE SET joining_until = excluded.joining_until WHERE agent_gateway_share_machines.joining_until <= ?",
            params![m.id, m.owner_id, s.owner_id, at + JOINING_MS, at],
        )?;
        Ok((took == 1, before.filter(|b| !b.is_empty())))
    })?;
    if !mine {
        return Ok(());
    }
    let done = issue(code, m, s, &host, &url, seal_key.clone(), providers).await;
    let (client, error) = match &done {
        Ok(client) => (client.as_str(), None),
        Err(e) => ("", Some(e.to_string())),
    };
    let stood = db.write(|c| -> code_sql::Result<bool> {
        // The share may have ended meanwhile: the machine forgets what it was just given.
        let stands: Option<i64> = c.query_row("SELECT 1 FROM agent_gateway_shares WHERE org_id = ? AND from_id = ?", params![m.owner_id, s.owner_id], |r| r.get(0)).optional()?;
        if let Some(b) = &before {
            revoke_client_on(c, &s.owner_id, b)?;
        }
        if stands.is_none() && !client.is_empty() {
            revoke_client_on(c, &s.owner_id, client)?;
        }
        c.execute(
            "UPDATE agent_gateway_share_machines SET org_id = ?, from_id = ?, client_id = ?, seal_key = ?, error = ?, joining_until = 0, ended = ? WHERE machine_id = ?",
            params![m.owner_id, s.owner_id, client, seal_key, error, i64::from(stands.is_none()), m.id],
        )?;
        Ok(stands.is_some())
    })?;
    if before.is_some() || !stood {
        code.send_gateway_revokes(&s.owner_id);
    }
    if !stood {
        return forget(code, m).await;
    }
    done.map(|_| ())
}

/// The key and the endpoint; the client's id.
async fn issue(code: &Code, m: &MachineRow, s: &Serving, host: &MachineRow, url: &str, seal_key: String, providers: Vec<agent_proto::ProviderId>) -> Result<String> {
    let suffix = super::api::random_hex(6);
    let org = code.owner_name_of(&m.owner_id);
    let mut name = format!("{} ({org})", m.name);
    name.truncate(name.floor_char_boundary(gateway_limits::NAME));
    let issue = Command::GatewayClientIssue { name, machine: None, seal_key, public: false, limits: sandbox_limits(&s.plan), by: Some(m.owner_id.clone()) };
    let issued = match on_host(code, host, format!("gw-share-issue-{}-{suffix}", m.id), issue, false).await {
        Reply::GatewayClient(i) => i,
        other => return Err(gateway::command_error("the gateway's computer", other)),
    };
    let client = issued.client.id.clone();
    if !remember(code, &s.owner_id, &m.owner_id, &issued, &m.owner_id)? {
        gateway::send_revoke(code, &s.owner_id, host, &client, RELAY).await;
        return Err(Error::Conflict("the gateway's computer runs a roll from before keys could be shared: update roll there".into()));
    }
    let endpoint = EndpointSpec {
        id: gateway_limits::ENDPOINT_ID.into(),
        name: format!("@{}'s model access", code.owner_name_of(&s.owner_id)),
        kind: EndpointKind::Gateway,
        base_url: url.to_string(),
        providers,
        url_env: None,
        key_env: None,
        key_ref: None,
        fallback: s.plan.fallback,
    };
    let set = Command::EndpointSet { endpoint, key: KeyChange::Set { sealed: issued.sealed } };
    match code.machine_command(m, format!("gw-share-join-{}-{suffix}", m.id), RELAY.into(), set, None).await {
        Reply::Ok => Ok(client),
        other => {
            // Nobody holds the key: it goes.
            code.db.sql().write(|c| revoke_client_on(c, &s.owner_id, &client))?;
            gateway::send_revoke(code, &s.owner_id, host, &client, RELAY).await;
            Err(gateway::command_error(&m.name, other))
        }
    }
}

/// `m` no longer uses a shared gateway: its endpoint goes, unless it's the org's own by now.
async fn forget(code: &Arc<Code>, m: &MachineRow) -> Result<()> {
    let db = code.db.sql();
    let own = gateway::plan(db, &m.owner_id)?.is_some_and(|p| p.member(&agent_proto::MachineId(m.id.clone())).is_some_and(|x| x.client.is_some()));
    if !own {
        let remove = Command::EndpointRemove { endpoint: gateway_limits::ENDPOINT_ID.into() };
        match code.machine_command(m, format!("gw-share-leave-{}-{}", m.id, super::api::random_hex(6)), RELAY.into(), remove, None).await {
            Reply::Ok => {}
            Reply::Error(e) if e.code == ErrorCode::NotFound => {}
            other => return Err(gateway::command_error(&m.name, other)),
        }
    }
    // Its key too, where only the sandboxes stopped using it.
    let from: Option<String> = db.write(|c| {
        let row: Option<(String, String)> =
            c.query_row("SELECT from_id, client_id FROM agent_gateway_share_machines WHERE machine_id = ? AND joining_until <= ?", params![m.id, code_sql::now_ms()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((from, client)) = row else { return Ok::<_, code_sql::Error>(None) };
        if !client.is_empty() {
            revoke_client_on(c, &from, &client)?;
        }
        c.execute("DELETE FROM agent_gateway_share_machines WHERE machine_id = ?", [&m.id])?;
        Ok(Some(from))
    })?;
    if let Some(from) = from {
        code.send_gateway_revokes(&from);
    }
    Ok(())
}

// ── starting and ending ──

/// Ends the org's share from `from` in one write: no key of it works from here. Whether there was
/// one.
fn end_on_record(code: &Code, org: &str, from: &str, by: &str) -> code_sql::Result<bool> {
    code.db.sql().write(|c| end_on(c, org, from, by))
}

fn end_on(c: &Conn<'_>, org: &str, from: &str, by: &str) -> code_sql::Result<bool> {
    if c.execute("DELETE FROM agent_gateway_shares WHERE org_id = ? AND from_id = ?", params![org, from])? == 0 {
        return Ok(false);
    }
    c.execute(
        "UPDATE agent_gateway_keys SET revoked_at = coalesce(revoked_at, ?), revoke_pending = 1 WHERE owner_id = ? AND org_id = ? AND revoked_at IS NULL",
        params![code_sql::now_ms(), from, org],
    )?;
    c.execute("DELETE FROM bot_gateway_clients WHERE owner_id = ? AND gateway_id = ?", params![org, from])?;
    c.execute("UPDATE agent_gateway_share_machines SET ended = 1 WHERE org_id = ? AND from_id = ?", params![org, from])?;
    crate::bots::audit(c, org, None, by, "gateway.unshared", &json!({ "from": from }))?;
    Ok(true)
}

/// `from`'s gateway goes to `org`: every share of it ends, and every machine on it forgets its
/// endpoint. But `org`'s, which are answered: they stay on it, as its own members. And the owners
/// whose machines [`kick`] tells.
pub(super) fn handed_over_on(c: &Conn<'_>, from: &str, org: &str, members: &[String], by: &str) -> code_sql::Result<(Vec<String>, Vec<String>)> {
    let orgs: Vec<String> = c.query("SELECT org_id FROM agent_gateway_shares WHERE from_id = ?", [from], |r| r.get(0))?;
    let stay: Vec<String> = c.query(
        "SELECT s.machine_id FROM agent_gateway_share_machines s JOIN agent_machines m ON m.id = s.machine_id WHERE s.org_id = ? AND s.from_id = ? AND s.ended = 0 AND m.revoked_at IS NULL",
        params![org, from],
        |r| r.get(0),
    )?;
    for o in &orgs {
        end_on(c, o, from, by)?;
    }
    for machine in &stay {
        c.execute("DELETE FROM agent_gateway_share_machines WHERE machine_id = ?", [machine])?;
    }
    for machine in members {
        c.execute(
            "INSERT INTO agent_gateway_share_machines (machine_id, org_id, from_id, client_id, seal_key, joining_until, ended) VALUES (?, ?, ?, '', '', 0, 1) ON CONFLICT (machine_id) DO UPDATE SET ended = 1",
            params![machine, from, from],
        )?;
    }
    Ok((stay, orgs))
}

/// Ends the org's share from `from`, if there is one: recorded now, and the host and the org's
/// machines told in the background (or as they next connect).
pub(super) fn end(code: &Arc<Code>, org: &str, from: &str, by: &str) -> Result<bool> {
    let ended = end_on_record(code, org, from, by)?;
    if ended {
        code.send_gateway_revokes(from);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let (code, org) = (code.clone(), org.to_string());
            rt.spawn(async move { kick(&code, &org).await });
        }
    }
    Ok(ended)
}

/// `owner`'s gateway goes: so does every share of it.
pub(super) fn end_all_from(code: &Arc<Code>, from: &str, by: &str) -> Result<()> {
    let orgs: Vec<String> = code.db.sql().query("SELECT org_id FROM agent_gateway_shares WHERE from_id = ?", [from], |r| r.get(0))?;
    for org in orgs {
        end(code, &org, from, by)?;
    }
    Ok(())
}

/// `org` set up a gateway of its own, which its work runs on from now.
pub(super) fn end_for_own(code: &Arc<Code>, org: &str, by: &str) -> Result<()> {
    if let Some((from, _)) = share(code.db.sql(), org)? {
        end(code, org, &from, by)?;
    }
    Ok(())
}

/// `person` may have left `org`: a share they can't stand behind ends.
pub(super) fn person_left(code: &Arc<Code>, org: &str, person: &str) -> Result<()> {
    if share(code.db.sql(), org)?.is_some_and(|(from, _)| from == person) && !runs(code, person, org)? {
        end(code, org, person, RELAY)?;
    }
    Ok(())
}

/// The gateway moved to another machine, which minted none of the shares' keys: the orgs' machines
/// get new ones (a bot gets its own at its next turn).
pub(super) fn moved(code: &Arc<Code>, from: &str) -> Result<()> {
    let orgs: Vec<String> = code.db.sql().write(|c| {
        c.execute(
            "UPDATE agent_gateway_keys SET revoked_at = coalesce(revoked_at, ?) WHERE owner_id = ? AND org_id IS NOT NULL",
            params![code_sql::now_ms(), from],
        )?;
        c.execute("DELETE FROM bot_gateway_clients WHERE gateway_id = ?", [from])?;
        c.execute("UPDATE agent_gateway_share_machines SET client_id = '' WHERE from_id = ?", [from])?;
        c.query("SELECT org_id FROM agent_gateway_shares WHERE from_id = ?", [from], |r| r.get(0))
    })?;
    for org in orgs {
        let code = code.clone();
        tokio::spawn(async move { kick(&code, &org).await });
    }
    Ok(())
}

// ── routes ──

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShareSet {
    #[serde(default = "yes")]
    sandboxes: bool,
}

fn yes() -> bool {
    true
}

/// A share's machines and bots, as both sides see them.
fn used_by(code: &Code, org: &str, from: &str) -> Result<(Vec<Value>, i64)> {
    let db = code.db.sql();
    let machines = db.query(
        "SELECT s.machine_id, m.name, s.client_id, s.error FROM agent_gateway_share_machines s JOIN agent_machines m ON m.id = s.machine_id \
         WHERE s.org_id = ? AND s.from_id = ? AND s.ended = 0 AND m.revoked_at IS NULL ORDER BY m.name",
        params![org, from],
        |r| Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "joined": !r.get::<_, String>(2)?.is_empty(), "error": r.get::<_, Option<String>>(3)? })),
    )?;
    let bots = db.query_row("SELECT count(DISTINCT bot_id) FROM bot_gateway_clients WHERE owner_id = ? AND gateway_id = ? AND client_id != ''", params![org, from], |r| r.get(0))?;
    Ok((machines, bots))
}

fn party(code: &Code, id: &str) -> Value {
    json!({ "id": id, "name": code.owner_name_of(id) })
}

/// `GET …/gateway/shares`: the orgs a person's gateway is used in, and the ones they run that it
/// could be.
pub(super) async fn list(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = manageable(&code, &caller, &owner)?;
    let db = code.db.sql();
    let rows: Vec<(String, bool, i64)> =
        db.query("SELECT org_id, sandboxes, created_at FROM agent_gateway_shares WHERE from_id = ? ORDER BY created_at", [&o.id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?)))?;
    let mut shares = Vec::with_capacity(rows.len());
    for (org, sandboxes, since) in &rows {
        let (machines, bots) = used_by(&code, org, &o.id)?;
        shares.push(json!({ "org": party(&code, org), "sandboxes": sandboxes, "since": since, "active": stands(&code, org, &o.id)?, "machines": machines, "bots": bots }));
    }
    let mut orgs = Vec::new();
    if o.kind == OwnerKind::User {
        for (id, _) in code.bot_orgs_of_owner(&o.id)?.0.iter().filter(|(id, a)| a.manages && !rows.iter().any(|(org, ..)| org == *id)) {
            // One with its own, or another person's, says so instead of being offered.
            let taken = match serving(&code, id)? {
                Some(s) if s.shared => Some(party(&code, &s.owner_id)),
                Some(_) => Some(party(&code, id)),
                None => None,
            };
            let mut org = party(&code, id);
            org["uses"] = taken.unwrap_or(Value::Null);
            orgs.push(org);
        }
        orgs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    }
    Ok(Json(json!({ "shares": shares, "orgs": orgs })))
}

/// A token's rules have to cover the org too: the gate asked them about the person's space only.
pub(super) fn reaches(ext: &axum::http::Extensions, org: &crate::model::Owner) -> Result<()> {
    use roll_auth::scope::{Action, Outcome, Resource};
    let there = Resource { product: "agents".into(), id: Some(org.name.clone()), ..Default::default() };
    match roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session) {
        Some(g) if g.allows(&there, Action::Admin) != Outcome::Allow => Err(Error::Forbidden(format!("this token can't manage {}'s agents", org.name))),
        _ => Ok(()),
    }
}

/// `PUT …/gateway/shares/{org} {sandboxes?}`: the org's bots, and its sandboxes unless told
/// otherwise, run on this person's gateway. Only the person's own, and only in an org they run.
pub(super) async fn put(State(code): State<Arc<Code>>, caller: Caller, ext: axum::http::Extensions, Path((owner, org)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let o = manageable(&code, &caller, &owner)?;
    let want: ShareSet = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid share: {e}")))?;
    if o.kind != OwnerKind::User {
        return Err(Error::Invalid(format!("{} is an organization: only a person's model access is used in another space", o.name)));
    }
    if code.config.gateway_public_url.is_none() {
        return Err(Error::Conflict("this roll doesn't serve gateways' addresses, which an organization reaches them by".into()));
    }
    let to = code.owner_or_404(&org)?;
    if to.kind != OwnerKind::Org || !runs(&code, &o.id, &to.id)? {
        return Err(Error::Forbidden(format!("only someone who runs {} can use their model access in it", to.name)));
    }
    reaches(&ext, &to)?;
    // Another person's that no longer stands makes room.
    if let Some((from, _)) = share(code.db.sql(), &to.id)?
        && from != o.id
        && !runs(&code, &from, &to.id)?
    {
        end(&code, &to.id, &from, RELAY)?;
    }
    let by = sender(&caller);
    let other = code.db.sql().write(|c| -> Result<Option<String>> {
        let Some(mut p) = gateway::plan_on(c, &o.id)? else { return Err(no_plan()) };
        if gateway::plan_on(c, &to.id)?.is_some() {
            return Err(Error::Conflict(format!("{} has model access of its own: remove it there first", to.name)));
        }
        let other: Option<String> = c.query_row("SELECT from_id FROM agent_gateway_shares WHERE org_id = ? AND from_id != ?", params![to.id, o.id], |r| r.get(0)).optional()?;
        if other.is_some() {
            return Ok(other);
        }
        gateway::ensure_address_on(c, &o, &mut p)?;
        c.execute(
            "INSERT INTO agent_gateway_shares (org_id, from_id, sandboxes, created_at) VALUES (?, ?, ?, ?) ON CONFLICT (org_id) DO UPDATE SET sandboxes = excluded.sandboxes",
            params![to.id, o.id, i64::from(want.sandboxes), code_sql::now_ms()],
        )?;
        crate::bots::audit(c, &to.id, None, &by, "gateway.shared", &json!({ "from": o.id, "sandboxes": want.sandboxes }))?;
        Ok(None)
    })?;
    if let Some(other) = other {
        return Err(Error::Conflict(format!("{} already uses @{}'s model access: stop that first", to.name, code.owner_name_of(&other))));
    }
    let (me, org) = (code.clone(), to.id.clone());
    tokio::spawn(async move { kick(&me, &org).await });
    list(State(code), caller, Path(owner)).await
}

/// `DELETE …/gateway/shares/{org}`: the org stops using it. Nothing there is a 204 too.
pub(super) async fn delete(State(code): State<Arc<Code>>, caller: Caller, Path((owner, org)): Path<(String, String)>) -> Result<StatusCode> {
    let o = manageable(&code, &caller, &owner)?;
    let to = code.owner_or_404(&org)?;
    end(&code, &to.id, &o.id, &sender(&caller))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET …/gateway/shared`: whose gateway this org uses, or `null`. Its providers and whether each
/// has an account that works: never an account.
pub(super) async fn shared(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = manageable(&code, &caller, &owner)?;
    let db = code.db.sql();
    let Some(s) = serving(&code, &o.id)?.filter(|s| s.shared) else { return Ok(Json(Value::Null)) };
    let (sandboxes, since): (bool, i64) =
        db.query_row("SELECT sandboxes, created_at FROM agent_gateway_shares WHERE org_id = ?", [&o.id], |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?))).optional()?.unwrap_or_default();
    let (machines, bots) = used_by(&code, &o.id, &s.owner_id)?;
    let host = store::machine(db, &s.plan.host.0)?;
    let mut providers = std::collections::BTreeMap::<String, bool>::new();
    if let Some(info) = host.as_ref().and_then(reported) {
        for a in &info.accounts {
            let name = serde_json::to_value(a.provider).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            *providers.entry(name).or_default() |= !matches!(a.state, AccountState::SignedOut | AccountState::Paused);
        }
        for u in info.settings.upstreams.iter().filter(|u| !u.disabled && info.keys.iter().any(|k| k.upstream == u.id && k.key != KeyState::None)) {
            providers.insert(serde_json::to_value(u.kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(), true);
        }
    }
    let providers: Vec<Value> = providers.into_iter().map(|(provider, ready)| json!({ "provider": provider, "ready": ready })).collect();
    Ok(Json(json!({ "from": party(&code, &s.owner_id), "sandboxes": sandboxes, "since": since, "machines": machines, "bots": bots, "providers": providers })))
}

/// `DELETE …/gateway/shared`: this org stops using the gateway shared with it.
pub(super) async fn leave(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<StatusCode> {
    let o = manageable(&code, &caller, &owner)?;
    if let Some((from, _)) = share(code.db.sql(), &o.id)? {
        end(&code, &o.id, &from, &sender(&caller))?;
    }
    Ok(StatusCode::NO_CONTENT)
}
