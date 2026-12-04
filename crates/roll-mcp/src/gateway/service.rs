//! MCP servers deployed as roll apps services (docs/mcp.md, "Upstreams"): an upstream registered
//! with `{service, path?}` in place of a URL, a Streamable-HTTP server that needs no public
//! address.
//!
//! - **Only a service of the upstream's own project.** roll apps keeps it in that project, and
//!   the workspace trusts it there (`Workspace::trusts`, kind `service`): checked when it's
//!   registered and again on every request, so a service moved to another project, or deleted,
//!   is refused, never followed. Whoever registers it must also be able to read the service, as
//!   a `GET` on it would decide.
//! - **Reached as the gateway reaches a stdio server.** Through apps' waking proxy in process
//!   ([`Apps::serve`]), which wakes a sleeping instance and reaches a closed one through apps'
//!   ingress: never an address or a hostname a tenant typed, and never the outbound client, whose
//!   `roll_net::PublicOnly` stays for URLs. The environment's own gates (its allow list, firewall,
//!   rate limit, private access) still apply to it.
//! - **Everything else is a remote upstream's.** Its credential (a value or a `roll://`
//!   reference) goes in the header it names; reviews, pins, curation, argument constraints,
//!   limits, hooks, recording and masking are the same code.

use super::stdio::{Apps, WAKE, read_served};
use super::{Bounds, Failure, Gateway, Posted};
use axum::body::Body;
use axum::extract::Request;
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

/// Whether the caller may read service `service` in `project`, as a `GET` on it would decide: a
/// token (a scoped grant, or a person's token within their session) needs `read` on that apps
/// service. A person in their own session is the project's admin, as the gate decided (apps isn't
/// a member product: a role holds no apps rule), as for a stdio server; no grant is the operator.
fn may_read(ext: &Extensions, project: &str, service: &str) -> Result<(), Error> {
    use roll_auth::scope::{Action, Outcome, Resource};
    let Some(token) = roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session) else { return Ok(()) };
    let there = Resource { product: "apps".into(), id: Some(service.to_string()), project: Some(project.to_string()), ..Default::default() };
    if [Some(token), roll_auth::SessionGrant::on(ext)].into_iter().flatten().all(|g| g.allows(&there, Action::Read) == Outcome::Allow) {
        return Ok(());
    }
    Err(Error::Forbidden(format!("an upstream on roll apps service {service} takes a token that may read that service too (read on apps)")))
}

impl Gateway {
    fn service_apps(&self) -> Result<&dyn Apps, String> {
        self.settings.stdio.as_deref().ok_or_else(|| "roll apps isn't on this server".to_string())
    }

    /// Whether `project` stands for roll apps service `service` now: apps keeps it there, and the
    /// workspace trusts it there. Roll's words when it doesn't.
    async fn service_in(&self, project: Option<&str>, service: &str) -> Result<(), String> {
        let apps = self.service_apps()?;
        let project = project.ok_or_else(|| "its project is gone".to_string())?.to_string();
        match apps.service_project(service.to_string()).await {
            None => return Err(format!("roll apps has no service {service}")),
            Some(p) if p != project => return Err(format!("roll apps service {service} isn't in project {project}")),
            Some(_) => {}
        }
        let ws = self.access.workspace.get().cloned().ok_or_else(|| "workspace projects aren't on this server".to_string())?;
        let (s, p) = (service.to_string(), project.clone());
        let trusted = super::blocking(move || Ok(ws.get(roll_workspace::Scope::All, &p).is_ok_and(|p| ws.trusts(&p, roll_workspace::Kind::Service, &s)))).await.unwrap_or(false);
        if !trusted {
            return Err(format!("project {project} doesn't stand for roll apps service {service}"));
        }
        Ok(())
    }

    /// A new upstream's `{service, path?}`, checked: on roll apps here, in a project, `shared`,
    /// with no `url` or `stdio`, a service of that project the caller may read. Its `url`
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
        may_read(ext, project, &service)?;
        self.service_in(Some(project), &service).await.map_err(|why| Error::BadRequest(format!("{why}: an upstream reaches only a service of its own project")))?;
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
