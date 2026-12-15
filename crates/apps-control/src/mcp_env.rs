//! The `mcp` environment (docs/apps/README.md, "The mcp environment"): where roll's MCP gateway
//! runs a stdio server as the service `mcp-<upstream>` (docs/mcp.md, "stdio servers").
//!
//! - **Only `mcp-` services run in it, and they run nowhere else** ([`check_env`]): checked
//!   at every deploy, promote and change of an environment.
//! - **Only the gateway changes them** ([`guard`]). Each of these is refused (403, naming
//!   `PATCH /v1/mcp/upstreams/{id}`) unless the request carries [`Gateway`]: a write to an `mcp-`
//!   service or to an `mcp` environment, a shell, exec or tunnel into one, its files, or its
//!   variables' values. The operator is refused too. rolld's `apps::ForMcp` sets [`Gateway`] in
//!   process on the gateway's own calls, after `stdio::narrow`. A client can never send it,
//!   because an extension is not a header. Making an `mcp-` service is the gateway's alone too
//!   ([`may_make`]). Why: the server holds its upstream's credential and its bridge's bearer.
//!   Code deployed past the gateway would get both, and the gateway's pins hash definitions,
//!   not behaviour. Reads stay as they are. Removing the service stays open to whoever may,
//!   so a server left behind can be cleaned up.
//! - **On a fleet** the node that took the request decides. A verified hop
//!   (`roll_cluster::Forwarded`) was let through there already. The gateway's call to a service
//!   another node owns carries its mark there as a signed forward attribute
//!   (`roll_cluster::Mark`, [`MARK`]), set by [`guard`] only for a request that has [`Gateway`]
//!   and the operator's standing it was made with. On the owner, [`guard`] turns a verified hop's
//!   mark back into [`Gateway`], and [`from_hop`] (rolld's layer, before its gate) into the
//!   operator's standing (`roll_auth::ActAsOperator`); nothing else changes there. An unsigned
//!   `x-roll-code-mark` is a 401 (`roll_cluster::accept_forwarded`).

use crate::{Apps, Error, Result};
use axum::extract::{Request, State};
use axum::http::{Extensions, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

/// The environment stdio servers run in.
pub const ENV: &str = "mcp";
/// What a stdio server's service is named with: `mcp-<upstream>`.
pub const PREFIX: &str = "mcp-";

/// The gateway's mark on its own calls (rolld's `apps::ForMcp`, in process, after
/// `stdio::narrow`). It is a request extension, never a header: no client can send it.
#[derive(Clone, Copy, Debug)]
pub struct Gateway;

/// The gateway's mark on a hop to a stdio server's service another node owns
/// (`roll_cluster::Mark`).
pub const MARK: &str = "mcp-gateway";

/// A verified hop the gateway's own call made (its signed [`MARK`]).
fn marked_hop(ext: &Extensions) -> bool {
    ext.get::<roll_cluster::Forwarded>().is_some_and(|f| f.mark.as_deref() == Some(MARK))
}

/// rolld's layer before its gate, on a fleet: the gateway's call to a service's route, signed on
/// to this node (its owner), stands as the operator here, as it did in process on the node that
/// took it ([`guard`] gives it [`Gateway`] back). Only under `/v1/apps/services/`, and never beside
/// an `Authorization` header (which the gate judges alone).
pub async fn from_hop(mut req: Request, next: Next) -> Response {
    if marked_hop(req.extensions()) && req.uri().path().starts_with("/v1/apps/services/") && !req.headers().contains_key(axum::http::header::AUTHORIZATION) {
        req.extensions_mut().insert(roll_auth::ActAsOperator);
    }
    next.run(req).await
}

/// A stdio server's service, by its name.
pub fn is_mcp_service(name: &str) -> bool {
    name.starts_with(PREFIX)
}

fn refused(what: &str) -> Error {
    Error::Forbidden(format!("{what} changes only through roll's MCP gateway, which reviews it: PATCH /v1/mcp/upstreams/{{id}} {{stdio}} (docs/mcp.md, \"stdio servers\")"))
}

/// Only `mcp-` services run in [`ENV`], and an `mcp-` service runs only there.
pub fn check_env(service: &str, env: &str) -> Result<()> {
    match (is_mcp_service(service), env == ENV) {
        (true, false) => Err(Error::Forbidden(format!("{service} is a stdio MCP server's service: it runs only in its {ENV} environment"))),
        (false, true) => Err(Error::Forbidden(format!("only a stdio MCP server's service (mcp-<name>, made by roll's MCP gateway) runs in the {ENV} environment: {service} isn't one"))),
        _ => Ok(()),
    }
}

/// Whether a service named `name` may be made, or a service renamed to it, by this request:
/// an `mcp-` one only by the gateway. Nothing is registered for that name yet, so the refusal
/// says how to register a server, not how to change one.
pub fn may_make(ext: &Extensions, name: &str) -> Result<()> {
    if is_mcp_service(name) && ext.get::<Gateway>().is_none() {
        return Err(Error::Forbidden(format!("names starting {PREFIX} are stdio MCP servers': register one with POST /v1/mcp/upstreams {{stdio}}, or choose another name")));
    }
    Ok(())
}

/// Whether a request to `/v1/apps/services/{id}/{rest}` would change the service or what runs in it, or reach
/// into what runs (a shell, an exec, a tunnel, its files, its variables' values). Removing the
/// service itself isn't one.
fn changes(method: &Method, rest: &str, upgrade: bool) -> bool {
    if upgrade {
        return true;
    }
    if *method == Method::GET || *method == Method::HEAD || *method == Method::OPTIONS {
        let last = rest.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        return matches!(last, "values" | "files" | "shell" | "exec" | "tunnel" | "screen");
    }
    !(*method == Method::DELETE && rest.trim_matches('/').is_empty())
}

/// The route layer on `/v1/apps/services/{id}/…`, before the request goes to the service's owner
/// ([`check_env`] and [`may_make`] cover the rest).
pub async fn guard(State(apps): State<Arc<Apps>>, mut req: Request, next: Next) -> Response {
    let ext = req.extensions();
    // The gateway's own call: if it goes on to the owner, its mark goes signed with it.
    if ext.get::<Gateway>().is_some() {
        if roll_auth::Operator::on(ext) {
            req.extensions_mut().insert(roll_cluster::Mark(MARK.into()));
        }
        return next.run(req).await;
    }
    if ext.get::<roll_cluster::Forwarded>().is_some() {
        if marked_hop(ext) {
            req.extensions_mut().insert(Gateway);
        }
        return next.run(req).await;
    }
    let Some(after) = req.uri().path().strip_prefix("/v1/apps/services/") else { return next.run(req).await };
    let (raw, rest) = after.split_once('/').unwrap_or((after, ""));
    if !changes(req.method(), rest, req.headers().contains_key(axum::http::header::UPGRADE)) {
        return next.run(req).await;
    }
    let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    let env = rest.strip_prefix("environments/").map(|e| decode(e.split('/').next().unwrap_or_default()));
    let id = decode(raw);
    let mcp = env.as_deref() == Some(ENV) || {
        let sid = id.clone();
        // A store that can't say refuses: what runs there is a credential's holder.
        match apps.db(move |s| s.service_any(&sid)).await {
            Ok((row, _)) => is_mcp_service(&row.name),
            Err(Error::NotFound(_)) => false,
            Err(e) => return e.into_response(),
        }
    };
    if mcp {
        return refused(&format!("{id} is a stdio MCP server's service ({ENV} environment): what runs there")).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_changes_a_stdio_servers_service() {
        let changes = |m: Method, rest: &str| changes(&m, rest, false);
        assert!(changes(Method::POST, "environments/mcp/deploys"));
        assert!(changes(Method::PATCH, "environments/mcp/variables"));
        assert!(changes(Method::PUT, "environments/mcp"));
        assert!(changes(Method::DELETE, "environments/mcp"));
        assert!(changes(Method::PATCH, ""));
        assert!(changes(Method::GET, "environments/mcp/variables/values"));
        assert!(changes(Method::GET, "environments/mcp/exec"));
        assert!(changes(Method::GET, "environments/mcp/files"));
        assert!(super::changes(&Method::GET, "environments/mcp/logs", true));
        assert!(!changes(Method::GET, "environments/mcp/deploys"));
        assert!(!changes(Method::GET, "environments/mcp/variables"));
        assert!(!changes(Method::GET, ""));
        assert!(!changes(Method::DELETE, ""));
    }
}
