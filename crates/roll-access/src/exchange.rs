//! RFC 8693 token exchange at the token endpoint (docs/permissions.md, "Narrowing a token for a
//! sub-agent"): `grant_type=urn:ietf:params:oauth:grant-type:token-exchange` with the caller's own
//! roll token as `subject_token` answers a child token its rules cover, for an hour at most and
//! never past it. The subject token is checked here as the gate checks it on any request (its
//! standing, a rotated secret, its addresses, its person), since the endpoint sits in front of
//! the gate. The child itself is `Store::create_child`'s.

use crate::store::{CHILD_MAX_MS, EXCHANGED, Grant, MAX_EXCHANGE_DEPTH, NewGrant};
use crate::{Access, Error, Standing};
use axum::http::{HeaderMap, header};
use roll_auth::scope::{Action, Effect, Scope};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

pub const GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
/// The one token type roll exchanges and issues (RFC 8693 §3).
pub const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
/// Exchanges one token may make a minute, per node: a fan-out of sub-agents, not a mint.
const EXCHANGES_PER_MINUTE: u32 = 60;

fn refused(why: &str) -> Error {
    Error::OAuth("invalid_grant", why.to_string())
}

fn invalid(why: impl Into<String>) -> Error {
    Error::OAuth("invalid_request", why.into())
}

/// A child of the subject token's grant, and its secret: what the token endpoint answers. `jkt`:
/// the DPoP key the request proved it holds (the child is bound to it).
pub async fn exchange(a: Arc<Access>, headers: &HeaderMap, f: &HashMap<String, String>, ip: Option<std::net::IpAddr>, jkt: Option<&str>) -> Result<(Grant, String), Error> {
    let get = |k: &str| f.get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    if get("actor_token").is_some() || get("actor_token_type").is_some() {
        return Err(invalid("actor_token isn't supported: a child acts as its subject token does (one token, one person)"));
    }
    let subject = get("subject_token").ok_or_else(|| invalid("subject_token is the roll token (rlt_… or rlo_…) to narrow"))?;
    if get("subject_token_type").as_deref() != Some(ACCESS_TOKEN_TYPE) {
        return Err(invalid(format!("subject_token_type is {ACCESS_TOKEN_TYPE}")));
    }
    if get("requested_token_type").is_some_and(|t| t != ACCESS_TOKEN_TYPE) {
        return Err(invalid(format!("requested_token_type, if given, is {ACCESS_TOKEN_TYPE}")));
    }
    // RFC 8707's `resource` (or RFC 8693's `audience`): roll's API, or its MCP server alone.
    let api = a.config.api_url.trim_end_matches('/').to_string();
    let mut mcp_only = false;
    for target in [get("resource"), get("audience")].into_iter().flatten() {
        match target.trim_end_matches('/') {
            t if t == api => {}
            t if t == crate::oauth::resource(&a) => mcp_only = true,
            _ => return Err(Error::OAuth("invalid_target", "resource is roll's API or its MCP server".into())),
        }
    }
    let expires_in = match get("expires_in") {
        None => CHILD_MAX_MS / 1000,
        Some(s) => s.parse::<i64>().ok().filter(|s| (1..=CHILD_MAX_MS / 1000).contains(s)).ok_or_else(|| invalid(format!("expires_in is 1 to {} seconds", CHILD_MAX_MS / 1000)))?,
    };
    let ask_otherwise = match get("ask_otherwise").as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(invalid("ask_otherwise is true or false")),
    };
    // Not roll's, or a refresh token: nothing to look up.
    if !(subject.starts_with(crate::store::TOKEN_PREFIX) || subject.starts_with(crate::store::ACCESS_PREFIX)) || !crate::checksum_ok(&subject) {
        return Err(refused("the subject token isn't a live roll token"));
    }
    let (a2, s2) = (a.clone(), subject.clone());
    let (parent, in_grace) = tokio::task::spawn_blocking(move || Ok::<_, Error>((a2.store.by_secret(&s2)?, a2.store.in_grace(&s2)?))).await.map_err(|e| Error::Internal(e.to_string()))??;
    let Some(parent) = parent else { return Err(refused("the subject token isn't a live roll token")) };
    // A DPoP-bound subject token is narrowed only with a proof by its key: a copy without the key
    // would otherwise trade for a child that works without one.
    if let Some(bound) = &parent.dpop_jkt
        && jkt != Some(bound.as_str())
    {
        return Err(Error::OAuth("invalid_dpop_proof", "the subject token is bound to a DPoP key: send a DPoP proof made with it".into()));
    }
    let now = code_sql::now_ms();
    match a.standing(&parent, now)? {
        Standing::Honoured => {}
        Standing::Decoy => {
            let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(|s| s.chars().filter(|c| !c.is_control()).take(120).collect::<String>());
            // Off the request, as the gate's: the refusal's timing doesn't tell a decoy apart.
            let a = a.clone();
            tokio::task::spawn_blocking(move || a.decoy_tripped(&parent, ip.map(|i| i.to_string()), "/v1/access/oauth/token", ua));
            return Err(refused("the subject token isn't a live roll token"));
        }
        _ => return Err(refused("the subject token isn't a live roll token")),
    }
    if in_grace {
        return Err(refused("this secret was rotated: it works until its grace ends, but makes no tokens (use the new one)"));
    }
    if parent.kind == "workload" {
        return Err(refused("a workload token can't make tokens"));
    }
    if !parent.ip_allow.is_empty() {
        let nets = crate::store::parse_ip_allow(&parent.ip_allow).unwrap_or_default();
        if !ip.is_some_and(|ip| nets.iter().any(|n| n.contains(&ip))) {
            return Err(refused("the subject token can't be used from this address"));
        }
    }
    // A person's token acts as them as they are now: one disabled or gone makes nothing.
    if let Some(user) = &parent.user {
        let people = a.people.get().cloned().ok_or_else(|| refused("the subject token isn't a live roll token"))?;
        if !matches!(people.person(user).await, Ok(Some(_))) {
            return Err(refused("the subject token isn't a live roll token"));
        }
    }
    let (a2, p2) = (a.clone(), parent.clone());
    let depth = tokio::task::spawn_blocking(move || a2.store.exchange_depth(&p2)).await.map_err(|e| Error::Internal(e.to_string()))??;
    if depth >= MAX_EXCHANGE_DEPTH {
        return Err(refused(&format!("this token was made by exchange {depth} deep: it can't be narrowed again (at most {MAX_EXCHANGE_DEPTH})")));
    }

    // The child's rules: given, its own (none given), and `scope=read-only` keeps only reads. Only
    // ever what the subject's own rules cover (not what an approval allowed it for a while).
    let read_only = match f.get("scope").map(|s| s.split_whitespace().collect::<Vec<_>>()).unwrap_or_default().as_slice() {
        [] | ["granted"] => false,
        ["read-only"] => true,
        _ => return Err(Error::OAuth("invalid_scope", "scope is read-only, or left out: the rules go in `rules`".into())),
    };
    let mut rules = match get("rules") {
        Some(r) => serde_json::from_str::<Scope>(&r).map_err(|e| invalid(format!("rules is a token's rules as JSON: {e}")))?,
        None => parent.rules.clone(),
    };
    if read_only {
        rules.0.iter_mut().for_each(|r| r.actions.retain(|a, e| *a == Action::Read && *e == Effect::Allow));
        rules.0.retain(|r| !r.actions.is_empty());
    }
    let problems = rules.problems();
    if !problems.is_empty() {
        return Err(invalid(problems.join("; ")));
    }
    if get("rules").is_some() {
        crate::never_match::check(&rules, &parent.rules).map_err(|e| invalid(e.to_string()))?;
    }
    if !parent.rules.covers(&rules) {
        return Err(Error::OAuth("invalid_scope", "a child's rules are within the subject token's: every rule must be within one of its own".into()));
    }
    if ask_otherwise && !parent.ask_otherwise {
        return Err(Error::OAuth("invalid_scope", "only a token that asks for anything else makes a child that does".into()));
    }
    let end = parent.expires_at.map_or(now + expires_in * 1000, |e| e.min(now + expires_in * 1000));
    // A product's own cap can only bring it forward; the token policy holds it as any token.
    let end = a.within_cap(&rules, Some(end)).unwrap_or(end);
    // The policy's rate cap brings the child's limit down, never refuses it (it's within the parent's).
    let rate = a.within_rate(parent.rate_per_minute)?;
    a.meets_policy(&rules, Some(end), rate).map_err(|e| invalid(e.to_string()))?;
    let name = match get("name") {
        Some(n) => n,
        None => format!("{} (narrowed)", parent.name.chars().take(64 - " (narrowed)".len()).collect::<String>()),
    };
    if !a.sign_ins.allow(&format!("{EXCHANGED}{}", parent.id), EXCHANGES_PER_MINUTE) {
        return Err(Error::TooMany(format!("at most {EXCHANGES_PER_MINUTE} exchanges a minute for one token")));
    }
    let new = NewGrant { name, rules, expires_at: Some(end), rate_per_minute: rate, ask_otherwise, ..Default::default() };
    let audience = (mcp_only || parent.mcp_only).then_some(crate::store::AUDIENCE_MCP);
    let (a2, p2) = (a.clone(), parent.clone());
    tokio::task::spawn_blocking(move || {
        let made = a2.store.create_child(&p2, &new, audience);
        if let Ok((child, _)) = &made {
            audit(&a2, &p2, child, depth + 1, ip);
        }
        made
    })
    .await
    .map_err(|e| Error::Internal(e.to_string()))?
    .map_err(|e| match e {
        Error::BadRequest(m) | Error::Conflict(m) => invalid(m),
        e => e,
    })
}

/// The exchange in the audit log, on the parent's grant (source `access`, `exchange`): the child it
/// made, its rules and end. Never a token.
fn audit(a: &Access, parent: &Grant, child: &Grant, depth: usize, ip: Option<std::net::IpAddr>) {
    let e = crate::store::AuditEvent {
        id: crate::new_id("aud"),
        at: code_sql::now_ms(),
        grant_id: Some(parent.id.clone()),
        grant_name: Some(parent.name.clone()),
        source: "access".into(),
        tool: None,
        method: "POST".into(),
        route: "/v1/access/oauth/token".into(),
        product: Some("access".into()),
        action: Some("admin".into()),
        resource: Some(child.id.clone()),
        decision: "exchange".into(),
        approval: None,
        status: 200,
        args: Some(json!({ "child": child.id, "created_by": child.created_by, "rules": child.rules, "expires_at": child.expires_at, "depth": depth })),
        ip: ip.map(|i| i.to_string()),
        duration_ms: 0,
        client: None,
        user: parent.user.clone(),
        connection: None,
        rule: None,
        outcome: None,
    };
    if let Some(e) = a.store.queue_audit(e) {
        a.store.audit(&e);
    }
}
