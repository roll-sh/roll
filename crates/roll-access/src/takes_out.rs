//! Moving something out of what a guardrail names (docs/permissions.md, "Guardrails"): it would
//! loosen the entry as surely as taking the entry away, so only the operator's own token does it,
//! as it alone loosens the policy. Which routes move something is the catalogue's
//! ([`crate::catalog::TakesOut`]); what they'd take out is read here, before anyone is asked to
//! approve it, and the products that move it ask again inside their write ([`roll_auth::Fixed`]).

use crate::Access;
use crate::catalog::{Row, TakesOut};
use crate::guardrails::Guard;
use roll_auth::Fixed;
use roll_auth::scope::Resource;
use roll_workspace::{Kind, Way};
use serde_json::Value;
use std::sync::Arc;

/// One thing a request takes somewhere else: how a refusal names it, where it is and where it
/// would be.
struct Left {
    what: String,
    was: Resource,
    is: Resource,
}

/// Holds `row`'s request when it takes something out of what an entry names ([`Guard::hit`]), or
/// when nobody can tell now ([`Guard::unsure`]).
pub(crate) async fn check(access: &Arc<Access>, guard: &Guard, row: &'static Row, method: &str, params: &[(String, String)], body: Option<&Value>) {
    let Some(way) = row.takes_out.filter(|_| !guard.fixed().is_empty()) else { return };
    let (a, fixed, method, params, body) = (access.clone(), guard.fixed().clone(), method.to_string(), params.to_vec(), body.cloned());
    let found = tokio::task::spawn_blocking(move || {
        let left = left(&a, &fixed, way, &method, &params, body.as_ref())?;
        Ok::<_, String>(left.into_iter().find_map(|l| fixed.frees(&l.was, &l.is).map(|s| (s.index, s.refusal(&l.what)))))
    })
    .await;
    match found {
        Ok(Ok(None)) => {}
        Ok(Ok(Some((index, why)))) => guard.moved(index, why),
        Ok(Err(e)) => {
            tracing::warn!(route = row.route, error = %e, "what a request takes out of a guardrail couldn't be read");
            guard.cant_tell();
        }
        Err(_) => guard.cant_tell(),
    }
}

fn left(access: &Access, fixed: &Fixed, way: TakesOut, method: &str, params: &[(String, String)], body: Option<&Value>) -> Result<Vec<Left>, String> {
    let param = |name: &str| params.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v.as_str());
    let said = |name: &str| body.and_then(|b| b[name].as_str()).map(str::trim).filter(|s| !s.is_empty());
    match way {
        TakesOut::Card | TakesOut::Home | TakesOut::Project => {
            let Some(ws) = access.workspace.get() else { return Ok(Vec::new()) };
            let (project, r#ref) = (param("id"), param("ref"));
            let way = match (way, Kind::parse(param("kind"))) {
                (TakesOut::Project, _) => Way::Gone(project),
                // No such kind: the workspace refuses it.
                (_, Err(_)) => return Ok(Vec::new()),
                (TakesOut::Home, Ok(kind)) => Way::Home { project, kind, r#ref },
                (_, Ok(kind)) if method == "DELETE" => Way::Off { project, kind, r#ref },
                (_, Ok(kind)) => Way::Onto { project, kind, r#ref },
            };
            let at = |product: &str, id: &str, projects: Vec<String>| Resource { also_in: projects, ..Resource::new(product, id) };
            let left = ws.leaving(way).map_err(|e| e.to_string())?;
            Ok(left.into_iter().map(|l| (l.kind.product(), l)).map(|(p, l)| Left { what: format!("{p} {}", l.r#ref), was: at(p, &l.r#ref, l.was), is: at(p, &l.r#ref, l.is) }).collect())
        }
        TakesOut::Service => {
            let (service, to) = match params.iter().find(|(k, _)| k == "tid") {
                // An accept: the service and where it was offered. One that isn't known is roll
                // apps' 404, and what it can't read here it asks again before it moves it.
                Some((_, tid)) => match access.resolvers.resolve("apps-transfer-sides", tid) {
                    Some(t) => (t.id, t.projects.and_then(|p| p.last().cloned())),
                    None => return Ok(Vec::new()),
                },
                None => (param("id").to_string(), said("project").map(str::to_string)),
            };
            let was = known(access.resource("apps", "service", &service))?;
            let is = Resource { project: to, ..Resource::new("apps", was.id.as_deref().unwrap_or_default()) };
            Ok(vec![Left { what: format!("apps {service}"), was, is }])
        }
        // A canvas and an entry keep a repo by its name.
        TakesOut::Repo => {
            let (owner, name) = (param("owner"), roll_auth::scope::bare_repo(param("repo")));
            renamed(access, format!("{owner}/{name}"), format!("{}/{}", said("owner").unwrap_or(owner), said("name").unwrap_or(name))).map(|l| l.into_iter().collect())
        }
        TakesOut::OrgName => {
            let (Some(ws), Some(to)) = (access.workspace.get(), said("name")) else { return Ok(Vec::new()) };
            let org = match ws.org(roll_workspace::Scope::All, param("org")) {
                Ok(org) => org.name,
                Err(roll_workspace::Error::NotFound(_) | roll_workspace::Error::Moved(_)) => return Ok(Vec::new()),
                Err(e) => return Err(e.to_string()),
            };
            let mut repos = ws.repos_shown_of(&org).map_err(|e| e.to_string())?;
            repos.extend(fixed.ids("code").filter(|id| id.split_once('/').is_some_and(|(o, _)| o.eq_ignore_ascii_case(&org))).map(str::to_string));
            let mut out = Vec::new();
            for repo in repos {
                let name = repo.split_once('/').map_or("", |(_, n)| n).to_string();
                out.extend(renamed(access, repo, format!("{to}/{name}"))?);
            }
            // Its agents go by its name, and its packages by theirs behind it.
            for product in ["agents", "packages"] {
                for id in fixed.ids(product) {
                    let (owner, rest) = id.split_at(id.find('/').unwrap_or(id.len()));
                    if owner.eq_ignore_ascii_case(&org) {
                        out.push(Left { what: format!("{product} {id}"), was: Resource::new(product, id), is: Resource::new(product, &format!("{to}{rest}")) });
                    }
                }
            }
            Ok(out)
        }
    }
}

/// A repo that gets another full name.
fn renamed(access: &Access, from: String, to: String) -> Result<Option<Left>, String> {
    if from.eq_ignore_ascii_case(&to) {
        return Ok(None);
    }
    let (was, is) = (known(access.resource("code", "repo", &from))?, known(access.resource("code", "repo", &to))?);
    Ok(Some(Left { what: format!("code {from}"), was, is }))
}

/// `r`, its projects read.
fn known(r: Resource) -> Result<Resource, String> {
    if r.unread { Err(format!("the project of {} {} couldn't be read", r.product, r.id.unwrap_or_default())) } else { Ok(r) }
}
