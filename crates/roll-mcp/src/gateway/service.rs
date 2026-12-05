//! MCP servers deployed as roll apps services (docs/mcp.md, "Upstreams"): an upstream registered
//! with `{service, path?}` in place of a URL, a Streamable-HTTP server that needs no public
//! address.
//!
//! - **Only a service of the upstream's own project.** roll apps keeps it in that project, and
//!   the workspace trusts it there (`Workspace::trusts`, kind `service`): checked when it's
//!   registered and again on every request, so a service moved to another project, or deleted,
//!   is refused, never followed. Only a web service: a worker has no endpoint to reach.
//! - **One rule for a person.** A project's admin registers one in their session or by their own
//!   token alike ([`may_reach`]), and picks it from the project's web services, which the gateway
//!   lists itself (`GET /v1/mcp/projects/{project}/services`): apps' own list is the operator's.
//! - **Reached as the gateway reaches a stdio server.** Through apps' waking proxy in process
//!   ([`Apps::serve`]), which wakes a sleeping instance and reaches a closed one through apps'
//!   ingress: never an address or a hostname a tenant typed, and never the outbound client, whose
//!   `roll_net::PublicOnly` stays for URLs. The environment's own gates (its allow list, firewall,
//!   rate limit, private access) still apply to it.
//! - **Everything else is a remote upstream's.** Its credential (a value or a `roll://`
//!   reference) goes in the header it names; reviews, pins, curation, argument constraints,
//!   limits, hooks, recording and masking are the same code.

use super::stdio::{AppService, Apps, WAKE, read_served};
use super::{Bounds, Failure, G, Gateway, Posted};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::Extensions;
use roll_access::Error;
use roll_access::upstreams::{Auth, ServiceTarget, Upstream};
use serde_json::Value;

/// The environment of the service a service upstream reaches.
pub const ENV: &str = "production";
/// The path its MCP endpoint is on when the registration names none.
pub const PATH: &str = "/mcp";
const PATH_MAX: usize = 256;

/// `path`: absolute, at most [`PATH_MAX`], letters, digits and `-._~/` only (no query, no `..`).
fn parse_path(v: Option<&Value>) -> Result<String, Error> {
    let path = match v {
        None | Some(Value::Null) => return Ok(PATH.to_string()),
        Some(Value::String(p)) => p.as_str(),
        Some(_) => return Err(Error::BadRequest("path is the service's MCP endpoint, such as /mcp".into())),
    };
    let ok = path.starts_with('/') && path.len() <= PATH_MAX && !path.contains("//") && !path.split('/').any(|seg| seg == "." || seg == "..") && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b));
    if !ok {
        return Err(Error::BadRequest(format!("path is the service's MCP endpoint: absolute, at most {PATH_MAX} characters of letters, digits and -._~/ (no query)")));
    }
    Ok(path.to_string())
}

/// Whether the caller may reach roll apps service `service` of `project` with an upstream: the
/// same for listing the project's services as for registering one on it, and the same for a
/// person in their session as by their own token.
///
/// - **The operator, and a person in their session:** the gate decided the request by the
///   project (`admin` on mcp there: its admin), as for a [stdio server](super::stdio). A role
///   holds no apps rule (apps isn't a member product), so nothing about apps is asked of them.
/// - **A person's own token:** what their session may, never more. It acts within that person
///   (their session's grant is on the request), and its own rules and their session both allow
///   `admin` on mcp in the project, as the gate asked of the request.
/// - **Any other token** (one the operator made): `read` on that apps service too, as a `GET` on
///   the service would decide.
fn may_reach(ext: &Extensions, project: &str, service: &str) -> Result<(), Error> {
    use roll_auth::scope::{Action, Outcome, Resource, Target};
    let Some(token) = roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session) else { return Ok(()) };
    if token.user.is_some() {
        let admin_there = Target::Create { product: "mcp".into(), project: Some(project.to_string()), environment: None };
        let session = roll_auth::SessionGrant::on(ext);
        if session.is_some_and(|s| [token, s].iter().all(|g| g.scope.outcome(&admin_there, Action::Admin) == Outcome::Allow)) {
            return Ok(());
        }
        return Err(Error::Forbidden(format!("an upstream on a roll apps service of project {project} takes being its admin, and a token of theirs that may admin mcp there")));
    }
    let there = Resource { product: "apps".into(), id: Some(service.to_string()), project: Some(project.to_string()), ..Default::default() };
    if token.allows(&there, Action::Read) == Outcome::Allow {
        return Ok(());
    }
    Err(Error::Forbidden(format!("an upstream on roll apps service {service} takes a token that may read that service too (read on apps)")))
}

/// `GET /v1/mcp/projects/{project}/services`: the project's web services an upstream may be
/// registered on, `[{id, name}]`, decided as registering one is (the gate's `admin` on mcp in the
/// project, then [`may_reach`] and the workspace's trust for each). For the dashboard's picker:
/// apps' own list (`/v1/apps/services`) is the operator's.
pub(super) async fn project_services(State(g): G, Path(project): Path<String>, ext: Extensions) -> Result<Json<Vec<serde_json::Value>>, Error> {
    let decided = ext.get::<roll_auth::InProject>().is_some_and(|p| p.0 == project);
    if !g.operator(&ext) && !decided {
        return Err(Error::Forbidden(format!("the services an upstream may be on in project {project} are its admins' to see")));
    }
    let apps = g.service_apps().map_err(|_| Error::BadRequest("MCP servers on roll apps need roll apps, which isn't on this server".into()))?;
    let ws = g.access.workspace.get().cloned().ok_or_else(|| Error::BadRequest("workspace projects aren't on this server".into()))?;
    let all = apps.services(project.clone()).await.map_err(|e| Error::Internal(format!("roll apps' services didn't read: {e}")))?;
    let p = project.clone();
    let shown = super::blocking(move || {
        let Ok(there) = ws.get(roll_workspace::Scope::All, &p) else { return Ok(None) };
        Ok(Some(all.into_iter().filter(|s| s.web && s.project == p && ws.trusts(&there, roll_workspace::Kind::Service, &s.id)).collect::<Vec<AppService>>()))
    })
    .await?
    .ok_or_else(|| Error::NotFound(format!("no project {project}")))?;
    Ok(Json(shown.into_iter().filter(|s| may_reach(&ext, &project, &s.id).is_ok()).map(|s| serde_json::json!({ "id": s.id, "name": s.name })).collect()))
}

impl Gateway {
    fn service_apps(&self) -> Result<&dyn Apps, String> {
        self.settings.stdio.as_deref().ok_or_else(|| "roll apps isn't on this server".to_string())
    }

    /// Whether `project` stands for roll apps service `service` now: apps keeps it there, and the
    /// workspace trusts it there. The service, or roll's words when it doesn't.
    async fn service_in(&self, project: Option<&str>, service: &str) -> Result<AppService, String> {
        let apps = self.service_apps()?;
        let project = project.ok_or_else(|| "its project is gone".to_string())?.to_string();
        let found = match apps.service(service.to_string()).await {
            None => return Err(format!("roll apps has no service {service}")),
            Some(s) if s.project != project => return Err(format!("roll apps service {service} isn't in project {project}")),
            Some(s) => s,
        };
        let ws = self.access.workspace.get().cloned().ok_or_else(|| "workspace projects aren't on this server".to_string())?;
        let (s, p) = (service.to_string(), project.clone());
        let trusted = super::blocking(move || Ok(ws.get(roll_workspace::Scope::All, &p).is_ok_and(|p| ws.trusts(&p, roll_workspace::Kind::Service, &s)))).await.unwrap_or(false);
        if !trusted {
            return Err(format!("project {project} doesn't stand for roll apps service {service}"));
        }
        Ok(found)
    }

    /// A new upstream's `{service, path?}`, checked: on roll apps here, in a project, `shared`,
    /// with no `url` or `stdio`, a web service of that project the caller may reach ([`may_reach`]).
    /// Its `url`
    /// ([`roll_access::upstreams::SERVICE_SCHEME`]).
    pub(super) async fn service_url(&self, fields: &serde_json::Map<String, Value>, auth: Auth, project: Option<&str>, ext: &Extensions) -> Result<String, Error> {
        if ["url", "stdio"].iter().any(|k| fields.get(*k).is_some_and(|v| !v.is_null())) {
            return Err(Error::BadRequest("an upstream is one of url, service or stdio".into()));
        }
        if auth == Auth::Oauth {
            return Err(Error::BadRequest("an MCP server on roll apps is reached privately with its project's credential: it's shared, never each person's own sign-in (oauth needs a remote server)".into()));
        }
        let service = match fields.get("service") {
            Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') => s.trim().to_string(),
            _ => return Err(Error::BadRequest("service is a roll apps service's id (svc_…)".into())),
        };
        let project = project.ok_or_else(|| Error::BadRequest("an upstream on roll apps is its project's: register it in the service's project (project)".into()))?;
        self.service_apps().map_err(|_| Error::BadRequest("MCP servers on roll apps need roll apps, which isn't on this server".into()))?;
        let path = parse_path(fields.get("path"))?;
        may_reach(ext, project, &service)?;
        let found = self.service_in(Some(project), &service).await.map_err(|why| Error::BadRequest(format!("{why}: an upstream reaches only a service of its own project")))?;
        if !found.web {
            return Err(Error::BadRequest(format!("roll apps service {service} ({}) isn't a web service: a worker or a cron job serves no HTTP, so there's no MCP endpoint to reach. Register a web service (run.type web)", found.name)));
        }
        Ok(ServiceTarget { id: service, environment: ENV.to_string(), path }.url())
    }

    /// One message to a service upstream, through apps' waking proxy: its project's trust read
    /// again first, its credential in the header it names.
    pub(super) async fn service_post(&self, up: &Upstream, credential: &Option<(String, reqwest::header::HeaderValue)>, headers: Vec<(String, String)>, msg: &Value, bounds: Bounds) -> Result<Posted, Failure> {
        let target = up.service.clone().ok_or_else(|| Failure::Unreachable("its roll apps service doesn't read".into()))?;
        if let Err(why) = self.service_in(up.project.as_deref(), &target.id).await {
            tracing::info!(upstream = %up.id, service = %target.id, "an upstream's roll apps service is no longer its project's: {why}");
            return Err(Failure::Unreachable(format!("{why}, so nothing was sent")));
        }
        let apps = self.service_apps().map_err(Failure::Unreachable)?;
        let mut req = Request::builder().method("POST").uri(target.path.as_str()).header("content-type", "application/json").header("accept", "application/json, text/event-stream");
        if let Some((name, value)) = credential {
            req = req.header(name.as_str(), value.clone());
        }
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        let req = req.body(Body::from(msg.to_string())).map_err(|_| Failure::Unreachable("its request couldn't be made".into()))?;
        let read = async move {
            let resp = apps.serve(target.id.clone(), target.environment.clone(), req).await;
            let status = resp.status().as_u16();
            // Its own refusal of the credential (or its environment's private gate): the upstream's
            // 401 or 403, as a remote one's.
            if matches!(status, 401 | 403) {
                return Ok(Posted { status, session: None, retry_after: None, answer: None });
            }
            read_served(resp, msg, bounds, &format!("nothing on roll apps service {} answers {}: it isn't deployed, or its MCP endpoint is another path", target.id, target.path)).await
        };
        tokio::time::timeout(bounds.timeout.max(WAKE), read).await.unwrap_or_else(|_| Err(Failure::Unreachable("it timed out".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_an_absolute_plain_path() {
        assert_eq!(parse_path(None).unwrap(), "/mcp");
        assert_eq!(parse_path(Some(&Value::from("/v1/mcp"))).unwrap(), "/v1/mcp");
        for bad in ["mcp", "/a/../b", "/mcp?x=1", "//evil.example/mcp", "/a b", "/a%2f"] {
            assert!(parse_path(Some(&Value::from(bad))).is_err(), "{bad}");
        }
    }

}
