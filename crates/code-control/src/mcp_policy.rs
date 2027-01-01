//! The deployment's MCP policy on roll code's own MCP server (`/v1/code/mcp`; docs/permissions.md,
//! "MCP policy"): roll-access's `mcp_lockdown`, `mcp_read_only`, `mcp_require_grant` and
//! `agents_ask` hold it as roll-mcp holds `/v1/mcp`, through the plug rolld hands roll code
//! ([`FlowPolicy`]). Its callers are never grants (rolld's gate sends those to `/v1/mcp`), so:
//!
//! - `mcp_require_grant` answers every caller 401, the operator's token too, as `/v1/mcp` answers
//!   the operator's;
//! - `mcp_lockdown` and `mcp_read_only` hold every caller but the operator's token (or an open
//!   daemon's), as they hold every grant on `/v1/mcp` and never the operator;
//! - what `agents_ask` covers is refused (`403 agents_ask`) for the same callers: roll code's MCP
//!   server has no approvals to wait on.

use crate::{Caller, Code, FlowPolicy};
use axum::http::Method;
use roll_auth::scope::Action;
use serde_json::Value;

/// The error code of a call `agents_ask` refuses: roll-access's `AskKind::AgentsAsk`.
pub const AGENTS_ASK: &str = "agents_ask";
/// Why: roll-access's `AskKind::AgentsAsk.words()` (rolld's tests keep them equal).
pub const AGENTS_ASK_WHY: &str = "roll's policy asks a person first when an agent does this";
/// The 401 under `mcp_require_grant`.
pub const REQUIRE_GRANT: &str = "this deployment takes agents only as scoped tokens or OAuth: connect to /v1/mcp";

/// The policy's defaults, when rolld hasn't plugged roll-access in.
struct Defaults;

impl FlowPolicy for Defaults {
    fn on(&self) -> bool {
        true
    }
    fn holds(&self, action: Action) -> bool {
        action == Action::Delete
    }
    fn about(&self, _: &str, _: &str, _: Option<&Value>) -> Option<(&'static str, Vec<Action>)> {
        None
    }
    fn lockdown(&self) -> bool {
        false
    }
    fn read_only(&self) -> bool {
        false
    }
    fn require_grant(&self) -> bool {
        false
    }
    fn agents_ask(&self, _: &str, _: Action) -> bool {
        false
    }
}

/// The policy rolld plugged in, or the defaults.
pub(crate) fn policy(code: &Code) -> &dyn FlowPolicy {
    match code.flow_policy.get() {
        Some(p) => p.as_ref(),
        None => &Defaults,
    }
}

/// What one request on `/v1/code/mcp` is held to.
#[derive(Clone, Debug)]
pub(crate) struct Conn {
    /// Outsiders' text is withheld: the connection asked (`?lockdown=1`), or the policy says so.
    pub lockdown: bool,
    /// Only read-only tools are listed and run (the policy's `mcp_read_only`).
    pub read_only: bool,
    /// The policy's `agents_ask` refuses what it covers: anyone but the operator.
    pub agents_ask: bool,
    /// The request's caller, its token looked up once for the request (never kept past it).
    pub caller: std::sync::Arc<crate::Result<Caller>>,
    /// The id (`tok_…`) of the owner token the caller is, read by the same lookup.
    pub token_id: Option<String>,
    /// Who sent it, for what the calls it makes take under an address.
    pub from: Option<String>,
}

impl Conn {
    /// The policy's hold on a request by `caller` that asked for `lockdown`; `Err`: the 401's
    /// message under `mcp_require_grant`.
    pub(crate) fn of(code: &Code, caller: crate::Result<(Caller, Option<String>)>, lockdown: bool) -> Result<Conn, &'static str> {
        let p = policy(code);
        if p.require_grant() {
            return Err(REQUIRE_GRANT);
        }
        let (caller, token_id) = match caller {
            Ok((c, id)) => (Ok(c), id),
            Err(e) => (Err(e), None),
        };
        let held = !matches!(caller, Ok(Caller::Admin));
        Ok(Conn { lockdown: lockdown || (held && p.lockdown()), read_only: held && p.read_only(), agents_ask: held, caller: std::sync::Arc::new(caller), token_id, from: None })
    }

    /// The token didn't resolve: revoked, expired or never valid.
    pub(crate) fn revoked(&self) -> bool {
        matches!(*self.caller, Err(crate::Error::Unauthorized))
    }
}

/// A call of a tool that isn't read-only, on a connection the policy holds to reading.
pub(crate) fn read_only_refusal(tool: &str) -> String {
    format!("{tool} isn't read-only, and roll's policy holds every agent connection to reading (mcp_read_only): tell the user")
}

/// Why `agents_ask` refuses a request a call of `tool` makes, if it does: the request's product and
/// actions as the catalogue gives them (else the tool's product and the method's action).
pub(crate) fn asks(code: &Code, tool: &str, method: &Method, path: &str, body: Option<&Value>) -> Option<String> {
    let p = policy(code);
    let path = path.split('?').next().unwrap_or(path);
    let (product, actions) = p.about(method.as_str(), path, body).unwrap_or_else(|| {
        let product = if tool.contains("agent") { "agents" } else { "code" };
        let action = match *method {
            Method::GET | Method::HEAD | Method::OPTIONS => Action::Read,
            Method::DELETE => Action::Delete,
            _ => Action::Write,
        };
        (product, vec![action])
    });
    actions.into_iter().find(|a| p.agents_ask(product, *a)).map(|action| {
        format!("refused by roll's policy: {AGENTS_ASK_WHY} ({AGENTS_ASK}: {tool} needs {action} on {product}). roll code's MCP server has no approvals to wait on. Tell the user what you were about to do; they can do it themselves, or connect you through /v1/mcp with a scoped token, where they can approve it")
    })
}
