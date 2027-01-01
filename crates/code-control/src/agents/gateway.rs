//! The owner's model gateway on the relay (docs/code/gateway.md): the plan ([`GatewayPlan`]: which
//! machine hosts it, the URLs members reach it by, which machines use it), and joining and leaving.
//! The relay never calls the gateway and never sees a key:
//!
//! - **Join** (`POST …/gateway/members`): the relay asks the host for a client key sealed to the
//!   member's seal key (`gateway.client.issue`; the member's `seal_key` comes from its mirrored
//!   `hello`), and passes the box on unchanged in the member's `endpoint.set` (id `roll-gateway`,
//!   kind `gateway`), which the member's daemon opens as an ordinary endpoint key. Only ciphertext
//!   crosses the relay, in memory, while forwarding; the plan records the client's id or why
//!   joining failed. A member that can't reach the host's network (a sandbox roll hosts, or any
//!   machine when the gateway runs on a sandbox) first gets a forwarded port (`forward.listen`,
//!   target `gateway`; `tunnel.rs` splices its streams to the host's loopback listener) and its
//!   endpoint is set at that port (`GatewayMember.relay`).
//! - **Leave** (`DELETE …/gateway/members/{machine}`): `endpoint.remove` on the member (best effort:
//!   it may be gone) and the client revoked on the host (that has to work, or the member stays
//!   with the error, for the owner to try again).
//! - **Move** (`POST …/gateway/move`, [`move_gateway`]): the host seals its keys and sign-ins to
//!   the new machine's seal key (`gateway.export`), the relay passes the box on unchanged
//!   (`gateway.import`), then the plan names the new machine, members join again, and the old host
//!   forgets it (`gateway.remove`, or at its next `hello`: `agent_gateway_retired`). A host too old
//!   to export moves its settings alone (`gateway.configure`), `left` naming what stayed ([`not_moved`]).
//! - **Hello** ([`member_hello`], spawned from the link, which runs on the node holding the
//!   owner's `agents:` lease): with `new_sandboxes`, a sandbox's first `hello` joins it; a member a
//!   move left without a key joins again; a machine the gateway moved away from forgets it.
//!
//! - **The public address** (`PUT …/gateway/public`, `POST …/gateway/keys`, `DELETE
//!   …/gateway/keys/{client}`; docs/code/gateway.md, "The public address"): one slug per gateway
//!   (`agent_gateway_slugs`), and a key per person or computer, minted by the host and sealed to
//!   the browser that asked. The relay keeps each key's SHA-256 (`agent_gateway_keys`, members'
//!   too) to refuse unknown keys at the address before anything reaches the host, and to revoke a
//!   key found leaked ([`Code::revoke_leaked_gateway_key`]). `public.rs` serves the address.
//!
//! Every route is the owner's (`Code::manages`): agent tokens get 403. The keys' routes take the
//! owner's people too (`gateway_me::person`), for their own keys; the rest of a person's page,
//! their accounts and sign-ins, is `gateway_me.rs`, and their caps, members' limits and leaving
//! are `gateway_people.rs`. Commands go through
//! [`Code::machine_command`] (a sleeping sandbox is woken) as the owner, or as `roll` for a sandbox's
//! automatic join.

use super::api::{live_machine, manageable, sender};
use super::store::{self, MachineRow};
use crate::api::Body;
use crate::{Caller, Code, Error, Result};
use agent_proto::{
    Command, EndpointKind, EndpointSpec, ErrorCode, GatewayJoin, GatewayKeyMade, GatewayKeyNew, GatewayMember, GatewayMove, GatewayMoved, GatewayPlan, GatewayPublic, GatewayPublicSet, KeyChange,
    KeyLimits, MachineId, ProviderId, Reply, TunnelTarget, gateway_limits, tunnel_limits,
};
use axum::extract::{Path, State};
use axum::Json;
use code_sql::{OptionalExtension, params};
use std::sync::Arc;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_gateway_plans (
    owner_id TEXT PRIMARY KEY,
    -- The plan, JSON (`agent_proto::GatewayPlan`): machines, URLs and client ids; never a key.
    json TEXT NOT NULL,
    -- Unix ms.
    updated_at INTEGER NOT NULL
);
-- Machines that still hold a gateway the owner moved or removed while they were away: each forgets
-- it (`gateway.remove`) as it next connects, unless it's the plan's host again by then.
CREATE TABLE IF NOT EXISTS agent_gateway_retired (
    machine_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    -- Unix ms.
    since INTEGER NOT NULL
);
-- Each gateway's public address: `<slug>.gateway.roll.sh`, the same wherever it runs.
CREATE TABLE IF NOT EXISTS agent_gateway_slugs (
    slug TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);
-- The gateway's client keys as the relay knows them: only their SHA-256 (the host mints them,
-- and the relay never sees one), to refuse an unknown key at the public address and to revoke one
-- found leaked. `public`: made for the public address (a machine's key isn't taken there).
CREATE TABLE IF NOT EXISTS agent_gateway_keys (
    key_hash TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    name TEXT NOT NULL,
    public INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    revoked_at INTEGER,
    -- Revoked here but not yet on the gateway's machine (it was away): sent as it next connects.
    revoke_pending INTEGER NOT NULL DEFAULT 0,
    -- Who made it (a roll user id): they may revoke it, as may whoever manages the gateway.
    created_by TEXT,
    -- The org it was made for, where the gateway is shared with one (`gateway_share.rs`): taken at
    -- the address only while that share stands.
    org_id TEXT
);
CREATE INDEX IF NOT EXISTS agent_gateway_keys_client ON agent_gateway_keys (owner_id, client_id);
"#;

/// Who a sandbox's automatic join, and what the relay does on its own, is sent as.
pub(super) const RELAY: &str = "roll";

pub(crate) fn plan(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Option<GatewayPlan>> {
    let json: Option<String> = db.query_row("SELECT json FROM agent_gateway_plans WHERE owner_id = ?", [owner_id], |r| r.get(0)).optional()?;
    Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
}

pub(super) fn plan_on(c: &code_sql::Conn<'_>, owner_id: &str) -> code_sql::Result<Option<GatewayPlan>> {
    let json: Option<String> = c.query_row("SELECT json FROM agent_gateway_plans WHERE owner_id = ?", [owner_id], |r| r.get(0)).optional()?;
    Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
}

pub(super) fn save_on(c: &code_sql::Conn<'_>, owner_id: &str, plan: &GatewayPlan) -> Result<()> {
    let json = serde_json::to_string(plan).map_err(|e| Error::Internal(e.into()))?;
    c.execute(
        "INSERT INTO agent_gateway_plans (owner_id, json, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT (owner_id) DO UPDATE SET json = excluded.json, updated_at = excluded.updated_at",
        params![owner_id, json, plan.updated_at as i64],
    )?;
    Ok(())
}

pub(super) fn now() -> u64 {
    code_sql::now_ms().max(0) as u64
}

pub(crate) fn no_plan() -> Error {
    Error::NotFound("the gateway (set it up first)".into())
}

/// `GET …/gateway`: the plan, or `null` while none is set up (no gateway is a state, not an error).
pub(super) async fn get_plan(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<Json<Option<GatewayPlan>>> {
    let o = manageable(&code, &caller, &owner)?;
    Ok(Json(plan(code.db.sql(), &o.id)?.map(|p| with_url(&code, p))))
}

/// The plan as it's answered: its public address's URL filled in.
pub(super) fn with_url(code: &Code, mut p: GatewayPlan) -> GatewayPlan {
    if let Some(public) = &mut p.public {
        public.url = code.gateway_url(&public.slug).unwrap_or_default();
    }
    p
}

/// `PUT …/gateway GatewayPlan`: the host, URLs, `new_sandboxes`, `fallback` and when the owner
/// acknowledged the notice. Members are the relay's (joining and leaving); any sent are ignored.
/// Another host while machines use the gateway is refused.
pub(super) async fn put_plan(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<GatewayPlan>> {
    let o = manageable(&code, &caller, &owner)?;
    // A plan sent without the members' limits keeps them (a client that doesn't know them).
    let keep_limits = b.get("member_limits").is_none();
    let mut wanted: GatewayPlan = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid gateway: {e}")))?;
    wanted.members.clear();
    // The public address is the relay's (`…/gateway/public`).
    wanted.public = None;
    let mut wanted = wanted.check().map_err(Error::Invalid)?;
    if wanted.acknowledged_at == 0 {
        return Err(Error::Invalid("read and acknowledge the notice first: every AI request from the machines that use the gateway goes out from its host".into()));
    }
    let host = live_machine(&code, &o, &wanted.host.0)?;
    wanted.updated_at = now();
    let had_host = plan(code.db.sql(), &o.id)?.map(|p| p.host);
    let (saved, before) = code.db.sql().write(|c| -> Result<(GatewayPlan, KeyLimits)> {
        let mut next = wanted.clone();
        let mut before = KeyLimits::default();
        if let Some(old) = plan_on(c, &o.id)? {
            if old.host != next.host && !old.members.is_empty() {
                return Err(Error::Conflict("machines use the gateway on its current host: remove the machines first".into()));
            }
            next.members = old.members;
            next.public = old.public;
            if keep_limits {
                next.member_limits = old.member_limits.clone();
            }
            before = old.member_limits;
        }
        save_on(c, &o.id, &next)?;
        unretire_on(c, &next.host.0)?;
        Ok((next, before))
    })?;
    // An org with a gateway of its own now stops using a person's.
    super::gateway_share::end_for_own(&code, &o.id, &sender(&caller))?;
    if had_host.as_ref() != Some(&saved.host) {
        code.follow_gateway(&o.id, &saved.host.0).await;
    }
    if saved.member_limits != before {
        // Members' keys take them now (the host is woken for it), or as it next connects.
        let (code, owner_id, by) = (code.clone(), o.id.clone(), sender(&caller));
        tokio::spawn(async move { super::gateway_people::apply_member_limits(&code, &owner_id, &host, &by).await });
    }
    Ok(Json(with_url(&code, saved)))
}

/// `DELETE …/gateway`: forget the plan (the host's gateway is removed with `gateway.remove`; a
/// host that still reports one forgets it as it next connects). Refused while machines use it.
pub(super) async fn delete_plan(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<axum::http::StatusCode> {
    let o = manageable(&code, &caller, &owner)?;
    // The orgs using it stop first: their machines forget it.
    if plan(code.db.sql(), &o.id)?.is_some_and(|p| p.members.is_empty()) {
        super::gateway_share::end_all_from(&code, &o.id, &sender(&caller))?;
    }
    code.db.sql().write(|c| -> Result<()> {
        let Some(old) = plan_on(c, &o.id)? else { return Err(no_plan()) };
        if !old.members.is_empty() {
            return Err(Error::Conflict("machines still use the gateway: remove the machines first".into()));
        }
        c.execute("DELETE FROM agent_gateway_plans WHERE owner_id = ?", [&o.id])?;
        // Its address and keys go with it: a gateway set up again gets new ones.
        c.execute("DELETE FROM agent_gateway_slugs WHERE owner_id = ?", [&o.id])?;
        c.execute("DELETE FROM agent_gateway_keys WHERE owner_id = ?", [&o.id])?;
        c.execute("DELETE FROM agent_gateway_links WHERE owner_id = ?", [&o.id])?;
        retire_on(c, &o.id, &old.host.0)?;
        Ok(())
    })?;
    code.agents.tunnels.close_owner(&code, &o.id, TunnelTarget::Gateway, None, "the gateway was removed");
    code.gateway_looked_at(&o.id);
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `POST …/gateway/members GatewayJoin` → the plan, once the member's endpoint is set. A failure
/// is recorded on the member (`error`) and answered with the daemon's status.
pub(super) async fn join(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<GatewayPlan>> {
    let o = manageable(&code, &caller, &owner)?;
    let want: GatewayJoin = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid join: {e}")))?;
    let member = live_machine(&code, &o, &want.machine.0)?;
    Ok(Json(join_machine(&code, &o.id, &member, want.url, want.providers, &sender(&caller)).await?))
}

/// Joins `member` to the owner's gateway (see the module doc).
pub(crate) async fn join_machine(code: &Code, owner_id: &str, member: &MachineRow, url: Option<String>, providers: Vec<ProviderId>, by: &str) -> Result<GatewayPlan> {
    let db = code.db.sql();
    let p = plan(db, owner_id)?.ok_or_else(no_plan)?;
    let host = match store::machine(db, &p.host.0)? {
        Some(h) if h.owner_id == owner_id && !h.revoked => h,
        _ => return Err(Error::Conflict("the gateway's host is gone: set the gateway up on another machine".into())),
    };
    let url = url.map(|u| u.trim().trim_end_matches('/').to_string());
    // A gateway's URLs are the owner's network (Tailscale, a LAN, Docker's bridge). A sandbox roll
    // hosts can't reach them, and nothing reaches a sandbox's own network: those go through a
    // port roll's relay forwards to the host's loopback listener ("Reachability").
    let relay = member.id != host.id && (must_relay(member, &host) || (url.is_none() && p.urls.is_empty()));
    let url = if relay {
        String::new()
    } else {
        match url {
            None if member.id == host.id => p.urls.first().map_or_else(|| loopback_url(&host), |u| u.url.clone()),
            None => p.urls.first().map(|u| u.url.clone()).ok_or_else(|| Error::Invalid("the gateway has no URL for machines to reach it by: add one".into()))?,
            Some(u) if p.urls.iter().any(|known| known.url == u) => u,
            // The host reaches itself on loopback.
            Some(u) if member.id == host.id && is_loopback_url(&u) => u,
            Some(u) => return Err(Error::Invalid(format!("{u} isn't one of the gateway's URLs"))),
        }
    };
    let Some(seal_key) = member.info.as_ref().and_then(|i| i.seal_key.clone()) else {
        return Err(Error::Conflict(format!("{} hasn't connected with a roll that seals keys yet: update roll there and start it", member.name)));
    };
    let providers = if providers.is_empty() {
        member.info.as_ref().map(|i| i.providers.iter().map(|p| p.id.clone()).collect()).unwrap_or_default()
    } else {
        providers
    };
    if providers.is_empty() {
        return Err(Error::Conflict(format!("{} has no providers to use the gateway yet", member.name)));
    }
    let suffix = super::api::random_hex(6);
    let earlier = p.member(&MachineId(member.id.clone())).cloned();
    // 1. Through the relay: the member's forwarded port first, its endpoint at that port.
    let url = if relay {
        let forward = Command::ForwardListen { forward: tunnel_limits::GATEWAY_FORWARD.into(), target: TunnelTarget::Gateway, endpoint: Some(gateway_limits::ENDPOINT_ID.into()) };
        match code.machine_command(member, format!("gw-fwd-{}-{suffix}", member.id), by.to_string(), forward, None).await {
            Reply::Forward(f) => f.url(),
            Reply::Error(e) if e.code == ErrorCode::Invalid => {
                let why = Reply::Error(agent_proto::ReplyError { code: ErrorCode::Conflict, message: format!("it can't reach the gateway through roll yet ({}): update roll there", e.message) });
                return Err(record_failure(code, owner_id, &member.id, "", &providers, &member.name, why));
            }
            other => return Err(record_failure(code, owner_id, &member.id, "", &providers, &member.name, other)),
        }
    } else {
        url
    };
    // 2. Its client key, sealed by the host straight to it.
    let issued = code
        .machine_command(
            &host,
            format!("gw-issue-{}-{suffix}", member.id),
            by.to_string(),
            Command::GatewayClientIssue {
                name: member.name.clone(),
                machine: Some(MachineId(member.id.clone())),
                seal_key,
                public: false,
                limits: Default::default(),
                by: None,
            },
            None,
        )
        .await;
    let issued = match issued {
        Reply::GatewayClient(i) => i,
        other => {
            if relay && earlier.is_none() {
                close_forward(code, member, by, &suffix).await;
            }
            return Err(record_failure(code, owner_id, &member.id, &url, &providers, "the gateway's host", other));
        }
    };
    if let Err(e) = remember_key(code, owner_id, &issued, false, None, None) {
        tracing::warn!(machine = %member.id, error = %e, "keeping a gateway key's hash");
    }
    // Its streams are let through from now: the endpoint checks the gateway's models as it's set.
    if relay {
        let pending = GatewayMember {
            machine: MachineId(member.id.clone()),
            url: url.clone(),
            relay,
            providers: providers.clone(),
            client: Some(issued.client.id.clone()),
            joined_at: now(),
            error: None,
        };
        update_member(code, owner_id, pending)?;
    }
    // 3. The endpoint.
    let spec = EndpointSpec {
        id: gateway_limits::ENDPOINT_ID.into(),
        name: format!("roll gateway on {}", host.name),
        kind: EndpointKind::Gateway,
        base_url: url.clone(),
        providers: providers.clone(),
        url_env: None,
        key_env: None,
        key_ref: None,
        fallback: p.fallback,
    };
    let set = code
        .machine_command(member, format!("gw-join-{}-{suffix}", member.id), by.to_string(), Command::EndpointSet { endpoint: spec, key: KeyChange::Set { sealed: issued.sealed } }, None)
        .await;
    if !matches!(set, Reply::Ok) {
        // Nobody holds the key: take it back.
        let revoke = Command::GatewayClientRevoke { client: issued.client.id.clone() };
        let _ = code.machine_command(&host, format!("gw-unissue-{}-{suffix}", member.id), by.to_string(), revoke, None).await;
        if relay {
            // The client just revoked is nobody's: back to what it had before.
            restore_member(code, owner_id, &member.id, earlier.clone())?;
            if earlier.is_none() {
                close_forward(code, member, by, &suffix).await;
            }
        }
        return Err(record_failure(code, owner_id, &member.id, &url, &providers, &member.name, set));
    }
    let entry = GatewayMember { machine: MachineId(member.id.clone()), url, relay, providers, client: Some(issued.client.id), joined_at: now(), error: None };
    update_member(code, owner_id, entry)
}

/// Whether `member` reaches `host`'s gateway only through roll's relay: it's a sandbox roll hosts
/// (no route to the owner's network), or the gateway runs on a sandbox (nothing reaches a
/// sandbox's network: sandboxes share none).
pub(crate) fn must_relay(member: &MachineRow, host: &MachineRow) -> bool {
    member.sandbox.as_ref().is_some_and(|s| !s.local) || host.sandbox.is_some()
}

/// The host's own loopback URL, at its gateway's port.
pub(crate) fn loopback_url(host: &MachineRow) -> String {
    let port = host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_ref()).map_or(8790, |g| g.settings.port);
    format!("http://{}:{port}", std::net::Ipv4Addr::LOCALHOST)
}

/// Stops the member's forwarded port (best effort: a machine that's away keeps listening, and its
/// streams are refused at the relay once it isn't a member).
pub(super) async fn close_forward(code: &Code, member: &MachineRow, by: &str, suffix: &str) {
    let close = Command::ForwardClose { forward: tunnel_limits::GATEWAY_FORWARD.into() };
    match code.machine_command(member, format!("gw-unfwd-{}-{suffix}", member.id), by.to_string(), close, None).await {
        Reply::Ok => {}
        other => tracing::info!(machine = %member.id, reply = ?other, "a machine leaving the gateway didn't close its forwarded port"),
    }
}

/// Puts the plan's member for `machine` back as it was (`None`: none).
fn restore_member(code: &Code, owner_id: &str, machine: &str, earlier: Option<GatewayMember>) -> Result<()> {
    code.db.sql().write(|c| -> Result<()> {
        let Some(mut p) = plan_on(c, owner_id)? else { return Ok(()) };
        p.members.retain(|m| m.machine.0 != machine);
        p.members.extend(earlier.clone());
        p.updated_at = now();
        save_on(c, owner_id, &p)
    })
}

/// Keeps `entry` as the plan's member for its machine (replacing an earlier one).
fn update_member(code: &Code, owner_id: &str, entry: GatewayMember) -> Result<GatewayPlan> {
    code.db.sql().write(|c| -> Result<GatewayPlan> {
        let Some(mut p) = plan_on(c, owner_id)? else { return Err(no_plan()) };
        let full = p.members.len() >= gateway_limits::CLIENTS;
        match p.members.iter_mut().find(|m| m.machine == entry.machine) {
            Some(m) => *m = entry.clone(),
            None if full => return Err(Error::Invalid(format!("at most {} machines use one gateway", gateway_limits::CLIENTS))),
            None => p.members.push(entry.clone()),
        }
        p.updated_at = now();
        save_on(c, owner_id, &p)?;
        Ok(p)
    })
}

/// Records why joining failed on the member (keeping a client it already had), and the error to
/// answer with.
fn record_failure(code: &Code, owner_id: &str, machine: &str, url: &str, providers: &[ProviderId], who: &str, reply: Reply) -> Error {
    let (code_, message) = match reply {
        Reply::Error(e) => (e.code, e.message),
        other => (ErrorCode::Internal, format!("unexpected answer: {}", serde_json::to_value(&other).map(|v| v["type"].to_string()).unwrap_or_default())),
    };
    let why = format!("{who}: {message}");
    let earlier = plan(code.db.sql(), owner_id).ok().flatten().and_then(|p| p.member(&MachineId(machine.to_string())).cloned());
    let entry = GatewayMember {
        machine: MachineId(machine.to_string()),
        url: earlier.as_ref().map_or_else(|| url.to_string(), |e| e.url.clone()),
        relay: earlier.as_ref().is_some_and(|e| e.relay),
        providers: earlier.as_ref().map_or_else(|| providers.to_vec(), |e| e.providers.clone()),
        client: earlier.as_ref().and_then(|e| e.client.clone()),
        joined_at: earlier.as_ref().map_or(0, |e| e.joined_at),
        error: Some(why.clone()),
    };
    if let Err(e) = update_member(code, owner_id, entry) {
        tracing::warn!(machine = %machine, error = %e, "recording a failed gateway join");
    }
    match code_ {
        ErrorCode::Invalid => Error::Invalid(why),
        ErrorCode::NotFound | ErrorCode::Conflict | ErrorCode::KeyGone => Error::Conflict(why),
        ErrorCode::MachineOffline | ErrorCode::Timeout => Error::Unavailable(why),
        ErrorCode::Provider | ErrorCode::Internal => Error::Unprocessable(why),
    }
}

/// `DELETE …/gateway/members/{machine}` → the plan without it.
pub(super) async fn leave(State(code): State<Arc<Code>>, caller: Caller, Path((owner, machine)): Path<(String, String)>) -> Result<Json<GatewayPlan>> {
    let o = manageable(&code, &caller, &owner)?;
    let db = code.db.sql();
    let p = plan(db, &o.id)?.ok_or_else(no_plan)?;
    let Some(entry) = p.member(&MachineId(machine.clone())).cloned() else { return Err(Error::NotFound(format!("machine {machine} in the gateway"))) };
    let by = sender(&caller);
    let suffix = super::api::random_hex(6);
    // The member forgets the endpoint; a machine that's gone or offline can't, and its key is
    // revoked below anyway.
    if let Some(m) = store::machine(db, &machine)?.filter(|m| m.owner_id == o.id && !m.revoked) {
        let remove = Command::EndpointRemove { endpoint: gateway_limits::ENDPOINT_ID.into() };
        match code.machine_command(&m, format!("gw-leave-{machine}-{suffix}"), by.clone(), remove, None).await {
            Reply::Ok => {}
            Reply::Error(e) if e.code == ErrorCode::NotFound => {}
            other => tracing::info!(machine = %machine, reply = ?other, "a machine leaving the gateway didn't remove its endpoint"),
        }
        if entry.relay {
            close_forward(&code, &m, &by, &suffix).await;
        }
    }
    // The host revokes its key: that has to happen (a key that still works is a key someone has).
    if let Some(client) = &entry.client
        && let Some(host) = store::machine(db, &p.host.0)?.filter(|h| h.owner_id == o.id && !h.revoked)
    {
        match code.machine_command(&host, format!("gw-revoke-{machine}-{suffix}"), by, Command::GatewayClientRevoke { client: client.clone() }, None).await {
            Reply::Ok => {}
            Reply::Error(e) if e.code == ErrorCode::NotFound => {}
            other => return Err(record_failure(&code, &o.id, &machine, &entry.url, &entry.providers, "revoking its key on the gateway's host", other)),
        }
    }
    let saved = code.db.sql().write(|c| -> Result<GatewayPlan> {
        let Some(mut p) = plan_on(c, &o.id)? else { return Err(no_plan()) };
        p.members.retain(|m| m.machine.0 != machine);
        p.updated_at = now();
        save_on(c, &o.id, &p)?;
        Ok(p)
    })?;
    // Its streams through the relay end (a new one is refused: it's no member now).
    code.agents.tunnels.close_owner(&code, &o.id, TunnelTarget::Gateway, Some(&machine), "the machine left the gateway");
    Ok(Json(saved))
}

/// A machine connected (in the background; the link never waits on it):
///
/// - a gateway the owner moved away or removed while it was away is forgotten here
///   (`gateway.remove`), unless it's the plan's host again;
/// - a member without a key (a join that didn't finish: it was offline when the gateway moved, or
///   joining failed) joins again, with the providers it had;
/// - with `new_sandboxes`, a sandbox that isn't a member yet joins.
///
/// Every other machine, and members that have their key, are left alone.
pub(crate) fn member_hello(code: &Arc<Code>, machine: &MachineRow) {
    let db = code.db.sql();
    super::gateway_share::hello(code, machine);
    let p = match plan(db, &machine.owner_id) {
        Ok(p) => p,
        Err(e) => return tracing::warn!(machine = %machine.id, error = %e, "reading the owner's gateway"),
    };
    let retired = match db.query_row("SELECT 1 FROM agent_gateway_retired WHERE machine_id = ?", [&machine.id], |r| r.get::<_, i64>(0)).optional() {
        Ok(r) => r.is_some(),
        Err(e) => return tracing::warn!(machine = %machine.id, error = %e, "reading the gateways to forget"),
    };
    let hosts = p.as_ref().is_some_and(|p| p.host.0 == machine.id);
    let join = p.as_ref().and_then(|p| match p.member(&MachineId(machine.id.clone())) {
        Some(m) if m.client.is_none() => Some(m.providers.clone()),
        Some(_) => None,
        None if machine.sandbox.is_some() && p.new_sandboxes && !hosts => Some(Vec::new()),
        None => None,
    });
    // Keys revoked while the gateway's machine was away (a leak found, a revoke it missed).
    let pending = match hosts {
        true => pending_revocations(db, &machine.owner_id).unwrap_or_else(|e| {
            tracing::warn!(machine = %machine.id, error = %e, "reading the gateway's keys to revoke");
            Vec::new()
        }),
        false => Vec::new(),
    };
    if hosts {
        code.gateway_looked_at(&machine.owner_id);
    }
    if !retired && join.is_none() && !hosts {
        return;
    }
    let (code, id, owner_id) = (code.clone(), machine.id.clone(), machine.owner_id.clone());
    tokio::spawn(async move {
        if hosts && let Ok(Some(host)) = store::machine(code.db.sql(), &id) {
            for client in pending {
                send_revoke(&code, &owner_id, &host, &client, RELAY).await;
            }
            // People who left, and members' keys' limits.
            super::gateway_people::host_hello(&code, &owner_id, &host).await;
        }
        // The row as this hello left it (its seal key, providers and gateway).
        let m = match store::machine(code.db.sql(), &id) {
            Ok(Some(m)) if !m.revoked => m,
            _ => return,
        };
        if retired {
            let holds = m.info.as_ref().and_then(|i| i.settings.as_ref()).is_some_and(|s| s.gateway.is_some());
            let forgot = if hosts || !holds {
                true
            } else {
                let remove = Command::GatewayRemove {};
                match code.machine_command(&m, format!("gw-forget-{id}-{}", super::api::random_hex(6)), RELAY.into(), remove, None).await {
                    Reply::Ok => {
                        tracing::info!(machine = %id, "a machine forgot the gateway that moved away from it");
                        true
                    }
                    other => {
                        tracing::info!(machine = %id, reply = ?other, "a machine didn't forget its old gateway yet");
                        false
                    }
                }
            };
            if forgot && let Err(e) = code.db.sql().write(|c| unretire_on(c, &id)) {
                tracing::warn!(machine = %id, error = %e, "noting a gateway forgotten");
            }
        }
        let Some(providers) = join else { return };
        match join_machine(&code, &owner_id, &m, None, providers, RELAY).await {
            Ok(_) => tracing::info!(machine = %id, "a machine joined the gateway as it connected"),
            Err(e) => tracing::info!(machine = %id, error = %e, "a machine didn't join the gateway as it connected"),
        }
    });
}

/// The host's revoke of `client`: done, it's no longer pending; else it's sent again as the host
/// next connects. Whether the host has it revoked now.
pub(crate) async fn send_revoke(code: &Code, owner_id: &str, host: &MachineRow, client: &str, by: &str) -> bool {
    let revoke = Command::GatewayClientRevoke { client: client.to_string() };
    let id = format!("gw-revoke-{client}-{}", super::api::random_hex(6));
    // An org's turn ending may be on another node than the gateway's machine.
    let sent = if code.agents.online(&host.id) { code.machine_command(host, id, by.to_string(), revoke, None).await } else { super::gateway_share::on_host(code, host, id, revoke, false).await };
    let done = match sent {
        Reply::Ok => true,
        Reply::Error(e) if e.code == ErrorCode::NotFound => true,
        other => {
            tracing::info!(client = %client, reply = ?other, "the gateway's machine revokes a key as it next connects");
            false
        }
    };
    if done {
        let cleared = code.db.sql().write(|c| -> code_sql::Result<()> {
            c.execute("UPDATE agent_gateway_keys SET revoke_pending = 0 WHERE owner_id = ? AND client_id = ?", params![owner_id, client])?;
            Ok(())
        });
        if let Err(e) = cleared {
            tracing::warn!(client = %client, error = %e, "noting a gateway key revoked");
        }
    }
    done
}

pub(crate) fn pending_revocations(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<String>> {
    db.query("SELECT DISTINCT client_id FROM agent_gateway_keys WHERE owner_id = ? AND revoke_pending = 1", [owner_id], |r| r.get(0))
}

/// Keeps an issued key's hash (a host from before hashes answers none: its keys aren't taken at
/// the public address, and aren't found when they leak).
/// A place held for it (`hold`) is given back in the same write.
pub(crate) fn remember_key(code: &Code, owner_id: &str, issued: &agent_proto::IssuedClient, public: bool, by: Option<&str>, hold: Option<&str>) -> Result<bool> {
    code.db.sql().write(|c| {
        if let Some(h) = hold {
            super::gateway_people::release_on(c, h)?;
        }
        remember_on(c, owner_id, issued, public, by)
    })
}

/// A guest link is spent in the same write that makes its key usable.
pub(super) fn remember_on(c: &code_sql::Conn<'_>, owner_id: &str, issued: &agent_proto::IssuedClient, public: bool, by: Option<&str>) -> Result<bool> {
    let Some(hash) = issued.key_hash.as_deref().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) else {
        return Ok(false);
    };
    let inserted = c.execute(
        "INSERT INTO agent_gateway_keys (key_hash, owner_id, client_id, name, public, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (key_hash) DO NOTHING",
        params![hash.to_ascii_lowercase(), owner_id, issued.client.id, issued.client.name, i64::from(public), now() as i64, by],
    )?;
    Ok(inserted == 1)
}

/// The owner's slug, made the first time (`<owner>-<4 random characters>`, until one is free).
fn ensure_slug_on(c: &code_sql::Conn<'_>, owner: &crate::model::Owner, p: &mut GatewayPlan) -> Result<()> {
    if p.public.is_some() {
        return Ok(());
    }
    let existing: Option<String> = c.query_row("SELECT slug FROM agent_gateway_slugs WHERE owner_id = ?", [&owner.id], |r| r.get(0)).optional()?;
    let slug = match existing {
        Some(s) => s,
        None => {
            let base = slug_base(&owner.name);
            let mut chosen = None;
            for _ in 0..16 {
                let slug = format!("{base}-{}", random_label(4));
                let taken: Option<i64> = c.query_row("SELECT 1 FROM agent_gateway_slugs WHERE slug = ?", [&slug], |r| r.get(0)).optional()?;
                if taken.is_none() {
                    c.execute("INSERT INTO agent_gateway_slugs (slug, owner_id, created_at) VALUES (?, ?, ?)", params![slug, owner.id, now() as i64])?;
                    chosen = Some(slug);
                    break;
                }
            }
            chosen.ok_or_else(|| Error::Conflict("no free public address was found: try again".into()))?
        }
    };
    p.public = Some(GatewayPublic { slug, on: false, url: String::new() });
    Ok(())
}

/// The gateway has an address, whether it's on for its owner's own keys or not: an org it's shared
/// with reaches it there.
pub(super) fn ensure_address_on(c: &code_sql::Conn<'_>, owner: &crate::model::Owner, plan: &mut GatewayPlan) -> Result<()> {
    if plan.public.is_none() {
        ensure_slug_on(c, owner, plan)?;
        plan.updated_at = now();
        save_on(c, &owner.id, plan)?;
    }
    Ok(())
}

/// An owner's name as a hostname's first part: lowercase letters, digits and hyphens, at most 40.
fn slug_base(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars().flat_map(char::to_lowercase) {
        let c = if ch.is_ascii_alphanumeric() { ch } else { '-' };
        if !(c == '-' && (out.is_empty() || out.ends_with('-'))) {
            out.push(c);
        }
        if out.len() >= 40 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "gateway".into() } else { out }
}

/// `n` random lowercase letters.
fn random_label(n: usize) -> String {
    let mut out = String::with_capacity(n);
    while out.len() < n {
        let mut b = [0u8; 16];
        roll_crypto::random(&mut b);
        // 234 = 26 × 9: no letter is likelier than another.
        out.extend(b.iter().filter(|&&x| x < 234).map(|&x| (b'a' + x % 26) as char).take(n - out.len()));
    }
    out
}

/// A manager can also turn on the public address in the same write as creating a guest link.
pub(super) fn set_public_on(c: &code_sql::Conn<'_>, owner: &crate::model::Owner, plan: &mut GatewayPlan, on: bool) -> Result<()> {
    ensure_slug_on(c, owner, plan)?;
    if let Some(public) = &mut plan.public {
        public.on = on;
    }
    plan.updated_at = now();
    save_on(c, &owner.id, plan)
}

/// `PUT …/gateway/public GatewayPublicSet` → the plan: the public address on (made the first time)
/// or off (every request through it refused at once, keys kept).
pub(super) async fn set_public(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<GatewayPlan>> {
    let o = manageable(&code, &caller, &owner)?;
    let want: GatewayPublicSet = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid public address: {e}")))?;
    if code.config.gateway_public_url.is_none() {
        return Err(Error::Conflict("this roll doesn't serve gateways' public addresses".into()));
    }
    let saved = code.db.sql().write(|c| -> Result<GatewayPlan> {
        let Some(mut p) = plan_on(c, &o.id)? else { return Err(no_plan()) };
        set_public_on(c, &o, &mut p, want.on)?;
        Ok(p)
    })?;
    if !want.on {
        code.agents.tunnels.close_owner(&code, &o.id, TunnelTarget::Gateway, Some(super::tunnel::LOCAL), "the gateway's public address was turned off");
    }
    Ok(Json(with_url(&code, saved)))
}

pub(super) fn key_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > gateway_limits::NAME || name.chars().any(char::is_control) {
        return Err(Error::Invalid(format!("a key's name is one line of 1 to {} bytes", gateway_limits::NAME)));
    }
    Ok(name.to_string())
}

/// `POST …/gateway/keys GatewayKeyNew` → [`GatewayKeyMade`]: a key for the public address, for a
/// person or a computer, minted by the host and sealed there to the asker's one-time `seal_key`;
/// the relay keeps its hash and who made it. Any of the owner's people makes their own; someone
/// who doesn't manage the gateway holds at most [`gateway_limits::PERSON_KEYS`] (a place held for
/// each key being made, in the write that counts them), and their keys take the members' limits
/// (`GatewayPlan::member_limits`): limits they send are refused.
pub(super) async fn new_key(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<GatewayKeyMade>> {
    let (o, person) = super::gateway_me::person(&code, &caller, &owner)?;
    let want: GatewayKeyNew = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid key: {e}")))?;
    super::api::check_seal_key(&want.seal_key)?;
    let name = key_name(&want.name)?;
    let asked = want.limits.check().map_err(Error::Invalid)?;
    if !person.manages && !asked.is_none() {
        return Err(Error::Forbidden(format!("only {}'s admins set limits: your keys take the members' limits", o.name)));
    }
    if code.config.gateway_public_url.is_none() {
        return Err(Error::Conflict("this roll doesn't serve gateways' public addresses".into()));
    }
    let db = code.db.sql();
    let (p, hold) = db.write(|c| -> Result<(GatewayPlan, Option<String>)> {
        let Some(mut p) = plan_on(c, &o.id)? else { return Err(no_plan()) };
        let hold = if person.manages {
            None
        } else {
            let held: i64 = c.query_row(
                "SELECT count(*) FROM agent_gateway_keys WHERE owner_id = ? AND created_by = ? AND public = 1 AND revoked_at IS NULL",
                params![o.id, person.id],
                |r| r.get(0),
            )?;
            let full = || Error::Conflict(format!("you hold {} keys already: revoke one first", gateway_limits::PERSON_KEYS));
            Some(super::gateway_people::hold_on(c, &o.id, &person.id, super::gateway_people::Hold::Key, usize::try_from(held).unwrap_or(usize::MAX), gateway_limits::PERSON_KEYS, full)?)
        };
        if p.public.is_none() {
            ensure_slug_on(c, &o, &mut p)?;
            save_on(c, &o.id, &p)?;
        }
        Ok((p, hold))
    })?;
    let give_back = || {
        if let Some(h) = &hold {
            super::gateway_people::release(&code, h);
        }
    };
    let host = match store::machine(db, &p.host.0)? {
        Some(h) if h.owner_id == o.id && !h.revoked => h,
        _ => {
            give_back();
            return Err(Error::Conflict("the gateway's machine is gone: set model access up again".into()));
        }
    };
    let limits = super::gateway_people::key_limits(&p, person.manages, asked);
    let issue = Command::GatewayClientIssue { name, machine: None, seal_key: want.seal_key, public: true, limits, by: Some(person.id.clone()) };
    let issued = match code.machine_command(&host, format!("gw-key-{}", super::api::random_hex(8)), sender(&caller), issue, None).await {
        Reply::GatewayClient(i) => i,
        other => {
            give_back();
            return Err(command_error(&host.name, other));
        }
    };
    if !remember_key(&code, &o.id, &issued, true, Some(&person.id), hold.as_deref())? {
        send_revoke(&code, &o.id, &host, &issued.client.id, &sender(&caller)).await;
        return Err(Error::Conflict(format!("{} runs a roll from before public keys: update roll there", host.name)));
    }
    let url = p.public.as_ref().and_then(|x| code.gateway_url(&x.slug)).unwrap_or_default();
    Ok(Json(GatewayKeyMade { client: issued.client, sealed: issued.sealed, url }))
}

/// `DELETE …/gateway/keys/{client}`: the key stops at the public address at once, and the host
/// revokes it (as it next connects, when it's away). Someone who doesn't manage the gateway
/// revokes only a key they made.
pub(super) async fn revoke_key(State(code): State<Arc<Code>>, caller: Caller, Path((owner, client)): Path<(String, String)>) -> Result<axum::http::StatusCode> {
    let (o, person) = super::gateway_me::person(&code, &caller, &owner)?;
    let db = code.db.sql();
    let p = plan(db, &o.id)?.ok_or_else(no_plan)?;
    if !person.manages {
        let by: Option<Option<String>> = db.query_row("SELECT created_by FROM agent_gateway_keys WHERE owner_id = ? AND client_id = ? AND public = 1", params![o.id, client], |r| r.get(0)).optional()?;
        match by {
            None => return Err(Error::NotFound(format!("key {client}"))),
            Some(by) if by.as_deref() != Some(person.id.as_str()) => return Err(Error::Forbidden(format!("only whoever made it, or {}'s admins, revoke a key", o.name))),
            Some(_) => {}
        }
    }
    db.write(|c| -> Result<()> {
        c.execute(
            "UPDATE agent_gateway_keys SET revoked_at = coalesce(revoked_at, ?), revoke_pending = 1 WHERE owner_id = ? AND client_id = ?",
            params![now() as i64, o.id, client],
        )?;
        c.execute("DELETE FROM agent_gateway_links WHERE owner_id = ? AND client_id = ?", params![o.id, client])?;
        Ok(())
    })?;
    if let Some(host) = store::machine(db, &p.host.0)?.filter(|h| h.owner_id == o.id && !h.revoked) {
        send_revoke(&code, &o.id, &host, &client, &sender(&caller)).await;
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

impl Code {
    /// The public address for `slug`, when this roll serves them (`Config::gateway_public_url`).
    pub(crate) fn gateway_url(&self, slug: &str) -> Option<String> {
        let base = url::Url::parse(self.config.gateway_public_url.as_deref()?).ok()?;
        let host = base.host_str()?;
        let port = base.port().map(|p| format!(":{p}")).unwrap_or_default();
        Some(format!("{}://{slug}.{host}{port}", base.scheme()))
    }

    /// A gateway key found where it shouldn't be (`Access::on_leaked`, prefix `rgk_`): it stops at
    /// the public address at once and the host revokes it (as it next connects, when it's away); a
    /// machine's key is issued again as the machine next connects. What was revoked, if it was one.
    pub fn revoke_leaked_gateway_key(self: &Arc<Self>, secret: &str) -> Option<String> {
        let hash = model_hash(secret);
        let db = self.db.sql();
        let found = db.write(|c| -> code_sql::Result<Option<(String, String, String, bool)>> {
            let row: Option<(String, String, String, i64)> = c
                .query_row("SELECT owner_id, client_id, name, public FROM agent_gateway_keys WHERE key_hash = ? AND revoked_at IS NULL", [&hash], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .optional()?;
            let Some((owner_id, client, name, public)) = row else { return Ok(None) };
            c.execute("UPDATE agent_gateway_keys SET revoked_at = ?, revoke_pending = 1 WHERE key_hash = ?", params![now() as i64, hash])?;
            c.execute("DELETE FROM agent_gateway_links WHERE owner_id = ? AND client_id = ?", params![owner_id, client])?;
            Ok(Some((owner_id, client, name, public != 0)))
        });
        let (owner_id, client, name, public) = match found {
            Ok(Some(f)) => f,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!(error = %e, "revoking a leaked gateway key");
                return None;
            }
        };
        if !public {
            // Its machine joins again (a new key) as it next connects.
            let cleared = db.write(|tx| -> Result<()> {
                let Some(mut p) = plan_on(tx, &owner_id)? else { return Ok(()) };
                for m in p.members.iter_mut().filter(|m| m.client.as_deref() == Some(client.as_str())) {
                    m.client = None;
                }
                save_on(tx, &owner_id, &p)
            });
            if let Err(e) = cleared {
                tracing::warn!(error = %e, "noting a member's leaked gateway key");
            }
        }
        // The host is told now when it's connected, else as it next connects (`pending_revocations`).
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let code = self.clone();
            let (owner, c) = (owner_id.clone(), client.clone());
            rt.spawn(async move {
                let db = code.db.sql();
                if let Ok(Some(p)) = plan(db, &owner)
                    && let Ok(Some(host)) = store::machine(db, &p.host.0)
                {
                    send_revoke(&code, &owner, &host, &c, RELAY).await;
                }
            });
        }
        Some(format!("a roll gateway key ({name}) of {}", self.owner_name_of(&owner_id)))
    }
}

/// A key's SHA-256, hex, as the gateway stores it (`model_gateway::store::key_hash`).
pub(crate) fn model_hash(key: &str) -> String {
    use roll_crypto::sha2::Digest;
    hex::encode(roll_crypto::sha2::Sha256::digest(key.as_bytes()))
}

/// `POST …/gateway/move GatewayMove` → [`GatewayMoved`]: the gateway runs on `to` from now on,
/// with everything it held (docs/code/gateway.md, "Moving it"):
///
/// 1. `to`'s `roll://` upstream keys are bound to the caller, as `gateway.configure` binds them.
/// 2. The gateway's machine seals its upstreams' keys and its accounts' sign-ins to `to`'s seal
///    key, read from `to`'s own `hello` and never from the caller (`gateway.export`), and the
///    relay passes the box on unchanged in `gateway.import`, the same settings with it (without
///    the old machine's listen addresses). Only ciphertext crosses the relay, in memory.
/// 3. Once `to` took it in, the plan names `to`, without URLs (they were the old machine's
///    network), and every member joins again: through roll where it can't reach `to` otherwise,
///    and `to` itself on loopback. One that can't now (offline) joins as it next connects.
/// 4. The old machine forgets the gateway (`gateway.remove`), or as it next connects when it's
///    away: two machines never keep using one sign-in.
///
/// Until 3, a failure leaves everything as it was: the old machine keeps serving, and `to` drops
/// what it took in.
pub(super) async fn move_gateway(State(code): State<Arc<Code>>, caller: Caller, ext: axum::http::Extensions, Path(owner): Path<String>, Body(b): Body) -> Result<Json<GatewayMoved>> {
    let o = manageable(&code, &caller, &owner)?;
    let want: GatewayMove = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid move: {e}")))?;
    if let Some(org) = &want.org {
        return super::gateway_handover::to_org(&code, &caller, &ext, &o, org, &want.to.0).await.map(Json);
    }
    let db = code.db.sql();
    let p = plan(db, &o.id)?.ok_or_else(no_plan)?;
    let to = live_machine(&code, &o, &want.to.0)?;
    if p.host.0 == to.id {
        return Err(Error::Invalid(format!("the gateway runs on {} already", to.name)));
    }
    let from = moving_from(db, &o.id, &p)?;
    let carry = Carry::new(&code, &o, &from, &to, &caller, &ext);
    let (by, move_id) = (carry.by.clone(), carry.move_id.clone());

    // 1. and 2.
    let imported = carry.take().await?;

    // 3.
    let switched = db.write(|c| -> Result<GatewayPlan> {
        let Some(mut p) = plan_on(c, &o.id)? else { return Err(no_plan()) };
        if p.host.0 != from.id {
            return Err(Error::Conflict("the gateway moved meanwhile".into()));
        }
        p.host = MachineId(to.id.clone());
        p.urls.clear();
        // The notice names the machine requests go out from: choosing it is reading it.
        p.acknowledged_at = now();
        p.updated_at = now();
        let mut kept = Vec::with_capacity(p.members.len());
        for mut m in std::mem::take(&mut p.members) {
            let live: Option<String> = c.query_row("SELECT id FROM agent_machines WHERE id = ? AND owner_id = ? AND revoked_at IS NULL", params![m.machine.0, o.id], |r| r.get(0)).optional()?;
            if live.is_some() {
                // Its key was the old machine's.
                m.client = None;
                m.error = None;
                kept.push(m);
            }
        }
        p.members = kept;
        save_on(c, &o.id, &p)?;
        unretire_on(c, &to.id)?;
        Ok(p)
    });
    let switched = match switched {
        Ok(p) => p,
        Err(e) => {
            carry.undo(true).await;
            return Err(e);
        }
    };
    code.follow_gateway(&o.id, &to.id).await;
    // Streams through roll went to the old machine; members open them again to the new one.
    code.agents.tunnels.close_owner(&code, &o.id, TunnelTarget::Gateway, None, "the gateway moved to another machine");
    // The orgs it's shared with get keys of the new machine's.
    super::gateway_share::moved(&code, &o.id)?;
    // The gateway's own machine first (it reaches it on loopback), then the rest by name.
    let mut members = switched.members.clone();
    members.sort_by_key(|m| m.machine.0 != to.id);
    for m in members {
        let Some(row) = store::machine(db, &m.machine.0)?.filter(|r| r.owner_id == o.id && !r.revoked) else { continue };
        if let Err(e) = join_machine(&code, &o.id, &row, None, m.providers.clone(), &by).await {
            tracing::info!(machine = %row.id, error = %e, "a machine didn't join the moved gateway now: it joins as it next connects");
        }
        if m.relay && row.id == to.id {
            // It reaches the gateway on loopback now.
            close_forward(&code, &row, &by, &move_id).await;
        }
    }

    // 4.
    let wiped = forget_old(&code, &o, &from, &carry).await?;
    let plan = plan(db, &o.id)?.unwrap_or(switched);
    Ok(Json(GatewayMoved { plan, left: imported.left, wiped }))
}

/// Step 4: the old machine forgets the gateway, now or (`false`) as it next connects.
pub(super) async fn forget_old(code: &Code, o: &crate::model::Owner, from: &MachineRow, carry: &Carry<'_>) -> Result<bool> {
    let wiped = match code.machine_command(from, format!("{}-retire", carry.move_id), carry.by.clone(), Command::GatewayRemove {}, None).await {
        Reply::Ok => true,
        other => {
            tracing::info!(machine = %from.id, reply = ?other, "the gateway's old machine forgets it as it next connects");
            code.db.sql().write(|c| retire_on(c, &o.id, &from.id))?;
            false
        }
    };
    if let Err(e) = super::endpoint_refs::bind_upstreams(code, o, from, None, &carry.asker).await {
        tracing::warn!(machine = %from.id, error = %e, "unbinding the old gateway machine's roll:// keys");
    }
    Ok(wiped)
}

/// What a gateway too old to export keeps when it moves (docs/code/gateway.md, "Moving it"): its
/// upstreams' sealed keys, its accounts' sign-ins and its public address's keys, by name. A
/// `roll://` key moves (the relay binds it to the new machine); a 1Password one is read there.
fn not_moved(from: &MachineRow) -> Vec<agent_proto::MoveLeft> {
    use agent_proto::{KeyState, MoveLeft};
    let Some(info) = from.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_ref()) else { return vec![] };
    let mut left: Vec<MoveLeft> = info
        .keys
        .iter()
        .filter(|k| k.key == KeyState::Sealed)
        .map(|k| {
            let name = info.settings.upstream(&k.upstream).map_or(k.upstream.as_str(), |u| u.name.as_str());
            MoveLeft { what: format!("{name}'s key"), why: agent_proto::gateway::MOVE_OLD_KEY.into() }
        })
        .collect();
    left.extend(info.accounts.iter().map(|a| {
        let who = a.email.as_deref().or(a.label.as_deref()).map(|w| format!(" ({w})")).unwrap_or_default();
        MoveLeft { what: format!("{}{who}", a.provider.label()), why: agent_proto::gateway::MOVE_OLD_SIGNIN.into() }
    }));
    if info.clients.iter().any(|c| c.public) {
        left.push(MoveLeft { what: "the public address's keys".into(), why: "the old machine's roll was too old to move them: make new ones".into() });
    }
    left
}

/// The gateway's machine, where a move starts.
pub(super) fn moving_from(db: &code_sql::Db, owner_id: &str, p: &GatewayPlan) -> Result<MachineRow> {
    match store::machine(db, &p.host.0)? {
        Some(h) if h.owner_id == owner_id && !h.revoked => Ok(h),
        _ => Err(Error::Conflict("the gateway's machine is gone, and its accounts and keys with it: remove model access and set it up again".into())),
    }
}

/// A move's first half, steps 1 and 2 of [`move_gateway`]: what `from` holds, taken in by `to`.
pub(super) struct Carry<'a> {
    code: &'a Code,
    /// Whose `to` is.
    owner: &'a crate::model::Owner,
    from: &'a MachineRow,
    to: &'a MachineRow,
    had_gateway: bool,
    pub by: String,
    pub asker: crate::SecretsAsker,
    pub move_id: String,
}

impl<'a> Carry<'a> {
    pub fn new(code: &'a Code, owner: &'a crate::model::Owner, from: &'a MachineRow, to: &'a MachineRow, caller: &Caller, ext: &axum::http::Extensions) -> Self {
        let move_id = format!("gwm_{}", super::api::random_hex(8));
        Carry { code, owner, from, to, had_gateway: reported_settings(to).is_some(), by: sender(caller), asker: crate::SecretsAsker::of(ext), move_id }
    }

    /// `command` to `to`, whose link another node may hold when it's another owner's.
    async fn tell(&self, what: &str, command: Command) -> Reply {
        let id = format!("{}-{what}", self.move_id);
        if self.from.owner_id == self.to.owner_id { self.code.machine_command(self.to, id, self.by.clone(), command, None).await } else { super::gateway_share::on_host(self.code, self.to, id, command, false).await }
    }

    /// `to` runs the gateway with everything `from` could hand it. A failure leaves both as they were.
    pub async fn take(&self) -> Result<agent_proto::GatewayImported> {
        let (from, to) = (self.from, self.to);
        let Some(seal_key) = to.info.as_ref().and_then(|i| i.seal_key.clone()) else {
            return Err(Error::Conflict(format!("{} hasn't connected with a roll that seals keys yet: update roll there and start it", to.name)));
        };
        let Some(mut settings) = reported_settings(from) else {
            return Err(Error::Conflict(format!("{} doesn't report its gateway: start roll there, then move it", from.name)));
        };
        // Listen addresses are the old machine's own (its tailnet, its LAN).
        settings.listen.clear();
        let settings = settings.check().map_err(Error::Invalid)?;
        super::endpoint_refs::bind_upstreams(self.code, self.owner, to, Some(&settings), &self.asker).await?;
        let export = Command::GatewayExport { move_id: self.move_id.clone(), seal_key };
        let sealed = match self.code.machine_command(from, format!("{}-export", self.move_id), self.by.clone(), export, None).await {
            Reply::GatewayExported { sealed } => Some(sealed),
            // A roll from before moves: its settings go, nothing sealed does (`not_moved` names it).
            Reply::Error(e) if e.code == ErrorCode::Invalid && e.message == agent_proto::UNKNOWN_COMMAND => None,
            other => {
                self.undo(false).await;
                return Err(command_error(&from.name, other));
            }
        };
        let taken = match sealed {
            Some(sealed) => self.tell("import", Command::GatewayImport { move_id: self.move_id.clone(), settings: Box::new(settings), sealed }).await,
            None => match self.tell("configure", Command::GatewayConfigure { settings: Box::new(settings) }).await {
                Reply::Ok => Reply::GatewayImported(agent_proto::GatewayImported { accounts: 0, keys: 0, left: not_moved(from) }),
                other => other,
            },
        };
        match taken {
            Reply::GatewayImported(i) => Ok(i),
            other => {
                self.undo(true).await;
                Err(command_error(&to.name, other))
            }
        }
    }

    /// A move that didn't happen: `to` drops what it took in when it had no gateway of its own
    /// before (as it next connects, when it doesn't answer now), and its `roll://` keys are unbound.
    pub async fn undo(&self, sent: bool) {
        let to = self.to;
        if sent && !self.had_gateway {
            match self.tell("undo", Command::GatewayRemove {}).await {
                Reply::Ok => {}
                other => {
                    tracing::info!(machine = %to.id, reply = ?other, "a machine a move didn't finish on forgets the gateway as it next connects");
                    if let Err(e) = self.code.db.sql().write(|c| retire_on(c, &to.owner_id, &to.id)) {
                        tracing::warn!(machine = %to.id, error = %e, "noting a gateway to forget");
                    }
                }
            }
        }
        if let Err(e) = super::endpoint_refs::bind_upstreams(self.code, self.owner, to, None, &self.asker).await {
            tracing::warn!(machine = %to.id, error = %e, "unbinding a move's roll:// keys");
        }
    }
}

/// A gateway's settings as its machine last reported them.
fn reported_settings(m: &MachineRow) -> Option<agent_proto::GatewaySettings> {
    m.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_ref()).map(|g| g.settings.clone())
}

/// A daemon's refusal as the route's answer, naming the machine.
pub(super) fn command_error(who: &str, reply: Reply) -> Error {
    match reply {
        Reply::Error(e) => {
            let why = format!("{who}: {}", e.message);
            match e.code {
                ErrorCode::Invalid => Error::Invalid(why),
                ErrorCode::NotFound | ErrorCode::Conflict | ErrorCode::KeyGone => Error::Conflict(why),
                ErrorCode::MachineOffline | ErrorCode::Timeout => Error::Unavailable(why),
                ErrorCode::Provider | ErrorCode::Internal => Error::Unprocessable(why),
            }
        }
        other => Error::Unprocessable(format!("{who}: unexpected answer {}", serde_json::to_value(&other).map(|v| v["type"].to_string()).unwrap_or_default())),
    }
}

/// `machine` forgets its gateway as it next connects ([`member_hello`]).
pub(super) fn retire_on(c: &code_sql::Conn<'_>, owner_id: &str, machine: &str) -> Result<()> {
    c.execute(
        "INSERT INTO agent_gateway_retired (machine_id, owner_id, since) VALUES (?, ?, ?) ON CONFLICT (machine_id) DO UPDATE SET owner_id = excluded.owner_id, since = excluded.since",
        params![machine, owner_id, now() as i64],
    )?;
    Ok(())
}

pub(super) fn unretire_on(c: &code_sql::Conn<'_>, machine: &str) -> Result<()> {
    c.execute("DELETE FROM agent_gateway_retired WHERE machine_id = ?", [machine])?;
    Ok(())
}

/// `http(s)://` to `localhost`, `127.x.x.x` or `[::1]`.
fn is_loopback_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_urls() {
        let v4 = std::net::Ipv4Addr::LOCALHOST;
        assert!(is_loopback_url(&format!("http://{v4}:8790")));
        assert!(is_loopback_url("http://localhost:8790/"));
        assert!(is_loopback_url("http://[::1]:8790"));
        assert!(!is_loopback_url(&format!("http://{}:8790", std::net::Ipv4Addr::new(100, 64, 0, 1))));
        assert!(!is_loopback_url(&format!("http://u@{v4}:8790")));
        assert!(!is_loopback_url("ftp://localhost"));
    }
}
