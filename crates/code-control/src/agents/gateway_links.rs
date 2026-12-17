//! A manager can give one guest a gateway key without giving them a roll account. The link's
//! token is the credential, never a gateway key. Only its hash is kept. The host mints the key
//! on an explicit claim and seals it directly to the guest's browser, as for a signed-in person.

use super::api::{check_seal_key, manageable};
use super::gateway::{self, RELAY, key_name, plan_on, remember_on, send_revoke};
use super::{gateway_me, gateway_people, store};
use crate::api::Body;
use crate::{Caller, Code, Error, Result, hash_token, new_id};
use agent_proto::{Command, GatewayPlan, GatewayRole, KeyLimits, Reply, gateway_limits};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use code_sql::{OptionalExtension, now_ms, params};
use roll_auth::credentials::{GATEWAY_LINK_PREFIX, checksum_ok, new_secret};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_gateway_links (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    created_by TEXT NOT NULL,
    name TEXT NOT NULL,
    limits_json TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    token_hash TEXT UNIQUE,
    -- One claim in flight. A dead relay cannot keep a link busy forever.
    attempt TEXT,
    held_until INTEGER NOT NULL DEFAULT 0,
    -- Once spent, just a record of which key belongs to a guest. No token hash remains.
    client_id TEXT
);
CREATE INDEX IF NOT EXISTS agent_gateway_links_owner ON agent_gateway_links (owner_id, client_id);
"#;

const DAY: i64 = 86_400_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewLink {
    name: String,
    limits: Option<KeyLimits>,
    #[serde(default)]
    enable_public: bool,
}

#[derive(Serialize)]
pub(super) struct Link {
    id: String,
    name: String,
    expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
}

fn gone() -> Error {
    Error::NotFound("this link has expired, was revoked, or has already been used".into())
}

fn unavailable() -> Error {
    Error::Unavailable("the gateway couldn't make a key right now. Try again shortly".into())
}

fn public_url(code: &Code, p: &GatewayPlan) -> Result<String> {
    p.public.as_ref().filter(|a| a.on).and_then(|a| code.gateway_url(&a.slug)).ok_or_else(|| Error::Conflict("the gateway's public address is off".into()))
}

/// Only the manager who creates a link sees its token, once. Links can never outlive their key.
pub(super) async fn create(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Response> {
    let (o, maker) = gateway_me::person(&code, &caller, &owner)?;
    if !maker.manages {
        return Err(Error::Forbidden("only gateway managers can share access".into()));
    }
    let want: NewLink = serde_json::from_value(b).map_err(|_| Error::Invalid("give the guest a name and optional key limits".into()))?;
    let name = key_name(&want.name)?;
    let token = new_secret(GATEWAY_LINK_PREFIX);
    let hash = hash_token(&token);
    let id = new_id("gwl");
    let expires_at = code.db.sql().write(|c| -> Result<i64> {
        let mut p = plan_on(c, &o.id)?.ok_or_else(gateway::no_plan)?;
        if code.config.gateway_public_url.is_none() {
            return Err(Error::Conflict("this roll doesn't serve gateways' public addresses".into()));
        }
        if want.enable_public && !p.public.as_ref().is_some_and(|a| a.on) {
            gateway::set_public_on(c, &o, &mut p, true)?;
        }
        public_url(&code, &p)?;
        let mut limits = want.limits.clone().unwrap_or(p.member_limits).check().map_err(Error::Invalid)?;
        // A guest has a single key. Its budget never draws on another person's day.
        limits.person = None;
        limits.per_person = false;
        let now = now_ms();
        let expires_at = limits.expires_at.and_then(|t| i64::try_from(t).ok()).unwrap_or(i64::MAX).min(now + DAY);
        if expires_at <= now {
            return Err(Error::Invalid("choose an end date in the future".into()));
        }
        c.execute("DELETE FROM agent_gateway_links WHERE owner_id = ? AND client_id IS NULL AND expires_at <= ?", params![o.id, now])?;
        let n: i64 = c.query_row("SELECT count(*) FROM agent_gateway_links WHERE owner_id = ? AND client_id IS NULL", [&o.id], |r| r.get(0))?;
        if n >= gateway_limits::CLIENTS as i64 {
            return Err(Error::Conflict("revoke an unused gateway link before making another".into()));
        }
        let limits = serde_json::to_string(&limits).map_err(|e| Error::Internal(e.into()))?;
        c.execute(
            "INSERT INTO agent_gateway_links (id, owner_id, created_by, name, limits_json, expires_at, token_hash) VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![id, o.id, maker.id, name, limits, expires_at, hash],
        )?;
        Ok(expires_at)
    })?;
    let link = Link { id, name, expires_at, client_id: None };
    Ok((StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(json!({ "link": link, "token": token }))).into_response())
}

/// Live links and the clients created through them. Never their tokens or any key material.
pub(super) async fn list(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<Json<Vec<Link>>> {
    let o = manageable(&code, &caller, &owner)?;
    Ok(Json(code.db.sql().query(
        "SELECT id, name, expires_at, client_id FROM agent_gateway_links WHERE owner_id = ? AND (expires_at > ? OR client_id IS NOT NULL) ORDER BY expires_at DESC, id",
        params![o.id, now_ms()],
        |r| Ok(Link { id: r.get(0)?, name: r.get(1)?, expires_at: r.get(2)?, client_id: r.get(3)? }),
    )?))
}

/// Revocation and claim serialize on the same row. If the guest won, revoke the resulting key.
pub(super) async fn revoke(State(code): State<Arc<Code>>, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<StatusCode> {
    let o = manageable(&code, &caller, &owner)?;
    let client = code.db.sql().write(|c| -> Result<Option<String>> {
        let client: Option<String> = c.query_row("SELECT client_id FROM agent_gateway_links WHERE owner_id = ? AND id = ?", params![o.id, id], |r| r.get(0)).optional()?.ok_or_else(gone)?;
        if client.is_none() {
            c.execute("DELETE FROM agent_gateway_links WHERE owner_id = ? AND id = ?", params![o.id, id])?;
        }
        Ok(client)
    })?;
    if let Some(client) = client {
        return gateway::revoke_key(State(code), caller, Path((owner, client))).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

impl Code {
    /// A link found by secret scanning can no longer be exchanged, including a claim in flight.
    pub fn revoke_leaked_gateway_link(&self, secret: &str) -> Option<String> {
        match self.db.sql().execute("DELETE FROM agent_gateway_links WHERE token_hash = ?", [hash_token(secret)]) {
            Ok(0) => None,
            Ok(_) => Some("a roll gateway guest link".into()),
            Err(e) => {
                tracing::warn!(error = %e, "revoking a leaked gateway link");
                None
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    token: String,
    seal_key: String,
}

struct Pending {
    id: String,
    maker: String,
    name: String,
    limits: String,
}

fn still_manages(code: &Code, owner: &str, maker: &str) -> Result<()> {
    match gateway_people::role_now(code, owner, maker)? {
        Some(GatewayRole::Owner | GatewayRole::Admin) => Ok(()),
        _ => Err(gone()),
    }
}

/// Public, with no session or owner token. Only a POST with a live link may wake a host.
/// Reserve it before waiting on the daemon, then spend it atomically with the key's activation.
pub(super) async fn claim(State(code): State<Arc<Code>>, Path(owner): Path<String>, Body(b): Body) -> Result<Response> {
    let Claim { token, seal_key } = serde_json::from_value(b).map_err(|_| Error::Invalid("a link token and seal_key are required".into()))?;
    if !token.starts_with(GATEWAY_LINK_PREFIX) || !checksum_ok(&token) {
        return Err(gone());
    }
    let o = code.owner_or_404(&owner)?;
    let db = code.db.sql();
    let hash = hash_token(&token);
    let link = db.query_row(
        "SELECT id, created_by, name, limits_json FROM agent_gateway_links WHERE owner_id = ? AND token_hash = ? AND expires_at > ?",
        params![o.id, hash, now_ms()],
        |r| Ok(Pending { id: r.get(0)?, maker: r.get(1)?, name: r.get(2)?, limits: r.get(3)? }),
    ).optional()?.ok_or_else(gone)?;
    check_seal_key(&seal_key)?;
    agent_proto::seal::check_public(&seal_key).map_err(Error::Invalid)?;
    still_manages(&code, &o.id, &link.maker)?;
    let limits: KeyLimits = serde_json::from_str(&link.limits).map_err(|e| Error::Internal(e.into()))?;
    let p = gateway::plan(db, &o.id)?.ok_or_else(gone)?;
    let url = public_url(&code, &p)?;
    let host = store::machine(db, &p.host.0)?.filter(|m| m.owner_id == o.id && !m.revoked).ok_or_else(unavailable)?;
    let attempt = new_id("gw-claim");
    let now = now_ms();
    let wait = code.agents.command_timeout() + code.config.sandboxes.wake_timeout;
    let until = now + wait.as_millis() as i64 + 30_000;
    if db.execute(
        "UPDATE agent_gateway_links SET attempt = ?, held_until = ? WHERE id = ? AND token_hash = ? AND expires_at > ? AND held_until <= ?",
        params![attempt, until, link.id, hash, now, now],
    )? != 1 {
        return Err(Error::Conflict("this link is already being claimed or has closed".into()));
    }
    let issue = Command::GatewayClientIssue { name: link.name, machine: None, public: true, by: Some(link.maker.clone()), limits: limits.clone(), seal_key };
    let reply = code.machine_command(&host, attempt.clone(), RELAY.into(), issue, None).await;
    let claimed = (|| {
        let Reply::GatewayClient(issued) = &reply else { return Err(unavailable()) };
        if !issued.client.public
            || issued.client.machine.is_some()
            || issued.client.created_by.as_deref() != Some(&link.maker)
            || issued.client.limits != limits
            || issued.sealed.check().is_err()
        {
            return Err(unavailable());
        }
        still_manages(&code, &o.id, &link.maker)?;
        db.write(|c| -> Result<()> {
            let current = plan_on(c, &o.id)?.ok_or_else(gone)?;
            if current.host != p.host || public_url(&code, &current)? != url {
                return Err(unavailable());
            }
            if c.execute(
                "UPDATE agent_gateway_links SET token_hash = NULL, client_id = ?, attempt = NULL, held_until = 0 WHERE id = ? AND attempt = ? AND expires_at > ?",
                params![issued.client.id, link.id, attempt, now_ms()],
            )? != 1 {
                return Err(gone());
            }
            if !remember_on(c, &o.id, issued, true, Some(&link.maker))? {
                return Err(unavailable());
            }
            Ok(())
        })?;
        Ok(([(header::CACHE_CONTROL, "no-store")], Json(json!({ "url": url, "sealed": issued.sealed, "limits": limits }))).into_response())
    })();
    if claimed.is_err() {
        // A failure gives the link back unless it was revoked. Never give out an uncommitted key.
        if let Err(e) = db.execute("UPDATE agent_gateway_links SET attempt = NULL, held_until = 0 WHERE id = ? AND attempt = ?", params![link.id, attempt]) {
            tracing::warn!(error = %e, "releasing a gateway link");
        }
        if let Reply::GatewayClient(issued) = reply {
            send_revoke(&code, &o.id, &host, &issued.client.id, RELAY).await;
        }
    }
    claimed
}
