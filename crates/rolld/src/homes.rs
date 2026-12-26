//! A project that's still home to something isn't deleted (docs/workspace.md, "HTTP API"): it would go
//! on running, and costing, where nobody in the project finds it any more. Each product is asked when
//! somebody deletes, since the workspace keeps the home of a thing that's gone (its id is never given
//! out again). `GET /v1/workspace/projects/{id}/homes` answers the same list.

use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use roll_access::Access;
use roll_workspace::{Kind, Project, Refusal, StillHome, Workspace};
use serde_json::Value;

use crate::products::{Product, Products};

/// How long every product together has to answer; past it nobody knows, and the delete waits.
const ANSWERED_IN: Duration = Duration::from_secs(20);

/// What it's called to a person.
fn what(kind: Kind) -> &'static str {
    match kind {
        Kind::Queue => "queues",
        Kind::Tasks => "Tasks server",
        Kind::Stream => "stream",
        Kind::Search => "search cluster",
        Kind::Redis => "Redis database",
        Kind::Nosql => "NoSQL database",
        Kind::Sqlite => "SQLite database",
        Kind::Mysql => "MySQL database",
        Kind::Postgres => "Postgres database",
        Kind::Bucket => "bucket",
        Kind::Repo => "repository",
        Kind::Service => "app",
        Kind::McpUpstream => "MCP server",
    }
}

/// The product that has to run here to say whether it's there, and where that says it. `None`: a repo,
/// which is its owner's and not the project's, and what's asked for by its project ([`still_home_to`]).
fn asks(kind: Kind, id: &str) -> Option<(Product, String)> {
    // A canvas takes any text as a ref: it stays one segment, never another route.
    let id = crate::previews::seg(id);
    Some(match kind {
        Kind::Queue => (Product::Queues, "/v1/queues/vhosts".into()),
        Kind::Tasks => (Product::Tasks, format!("/v1/tasks/servers/{id}")),
        Kind::Stream => (Product::Streams, format!("/v1/streams/{id}")),
        Kind::Search => (Product::Search, format!("/v1/search/clusters/{id}")),
        Kind::Redis => (Product::Redis, format!("/v1/redis/databases/{id}")),
        Kind::Nosql => (Product::Nosql, format!("/v1/nosql/databases/{id}")),
        Kind::Sqlite => (Product::Sqlite, format!("/v1/sqlite/databases/{id}")),
        Kind::Mysql => (Product::Mysql, format!("/v1/mysql/databases/{id}")),
        Kind::Postgres => (Product::Postgres, format!("/v1/projects/{id}")),
        Kind::Bucket => (Product::Storage, format!("/v1/storage/buckets/{id}")),
        Kind::Repo | Kind::Service | Kind::McpUpstream => return None,
    })
}

/// Its name, if the answer has it: one's own, or a list's (queues have no route for just one), where
/// what it goes by is its `ref`, or its name if it says none.
fn named(kind: Kind, answer: &Value, id: &str) -> Option<String> {
    // Every deployment's own Tasks server: nobody made it or can delete it.
    if (kind, id) == (Kind::Tasks, "default") {
        return None;
    }
    let one = match answer {
        Value::Array(all) => all.iter().find(|v| v["ref"].as_str().or(v["name"].as_str()) == Some(id))?,
        one => one,
    };
    Some(one["name"].as_str().unwrap_or(id).to_string())
}

/// A project's apps as roll apps lists them: an app's project is in its own row, and it gets a home
/// in the workspace only when it's moved.
async fn apps_of(api: &crate::secrets::Api, project: &str) -> Result<Vec<StillHome>, String> {
    let (status, answer) = api.call_async(Method::GET, &format!("/v1/apps/projects/{project}/services"), None).await.map_err(|e| e.to_string())?;
    match answer.as_array().filter(|_| status.is_success()) {
        Some(all) => Ok(all
            .iter()
            .filter_map(|v| v["id"].as_str().map(|id| StillHome { kind: Kind::Service, r#ref: id.into(), name: v["name"].as_str().unwrap_or(id).into() }))
            .collect()),
        None => Err(format!("apps: {status}")),
    }
}

/// Everything `at` is still home to. `Err`: why that can't be told.
async fn still_home_to(ws: &Workspace, at: &Project, api: &crate::secrets::Api, access: &Access, on: Products, apps_elsewhere: bool) -> Result<Vec<StillHome>, String> {
    let project = &at.id;
    let mut here = match on.on(Product::Apps) {
        true => apps_of(api, project).await?,
        false if apps_elsewhere => return Err("roll apps runs on another node".into()),
        // No node says it runs roll apps, which is also so while those that do start again.
        false if at.resources.iter().any(|r| r.kind == Kind::Service) => return Err("roll apps runs nowhere now, and an app is on the canvas".into()),
        false => Vec::new(),
    };
    // roll-access keeps them on every node. Their routes join the API after what `api` calls was set.
    let servers = access.upstreams().map_err(|e| e.to_string())?;
    here.extend(servers.iter().filter(|u| u.project.as_ref() == Some(project)).map(|u| StillHome { kind: Kind::McpUpstream, r#ref: u.id.clone(), name: u.name.clone() }));
    let mut things: Vec<(Kind, String, bool)> = Vec::new();
    for (kind, id) in ws.homes_of_project(project).map_err(|e| e.to_string())? {
        things.push((Kind::parse(&kind).map_err(|e| e.to_string())?, id, true));
    }
    // With no home anywhere (an admin's create that names no project gives none, and what goes by a name can't have one:
    // `members::HOME_KINDS`), the one canvas it's on is where people find it.
    for r in &at.resources {
        let homed = ws.home_of(r.kind, &r.r#ref).map_err(|e| e.to_string())?.is_some();
        if !homed && ws.projects_of(r.kind.as_str(), &r.r#ref).map_err(|e| e.to_string())?.len() == 1 {
            things.push((r.kind, r.r#ref.clone(), false));
        }
    }
    for (kind, id, homed) in things {
        let Some((product, path)) = asks(kind, &id) else { continue };
        let what = what(kind);
        if !on.on(product) {
            return Err(format!("this node doesn't run what has {what} {id}"));
        }
        let (status, answer) = api.call_async(Method::GET, &path, None).await.map_err(|e| e.to_string())?;
        match status {
            // The product says so, in words: a route that isn't there answers a bare 404, which tells
            // nothing about the thing.
            StatusCode::NOT_FOUND if answer["error"].is_string() => {}
            // A person's own search cluster stays theirs, whatever canvas it was on.
            _ if !homed && kind == Kind::Search && answer["owner"].is_string() => {}
            s if s.is_success() => here.extend(named(kind, &answer, &id).map(|name| StillHome { kind, r#ref: id, name })),
            s => return Err(format!("{what} {id}: {s}")),
        }
    }
    Ok(here)
}

/// Refuses to delete a project that's home to something, naming all of it (409 `not_empty`). In doubt
/// it's a 503. `GET …/homes` answers the list.
///
/// Asked before the other products' hooks (rolld registers it first), so nobody confirms the loss of a
/// project's secrets to hear it can't be deleted anyway. The workspace asks both on a blocking
/// thread (`roll_workspace::api`), the only place `block_on` may wait.
pub fn guard(workspace: &Arc<Workspace>, access: &Arc<Access>, api: crate::secrets::Api, on: Products, cluster: Arc<roll_cluster::Cluster>) {
    // The workspace holds its hooks: they hold it, and what holds it, weakly.
    let (weak, access, run) = (Arc::downgrade(workspace), Arc::downgrade(access), tokio::runtime::Handle::current());
    let ask = Arc::new(move |project: &Project| -> Result<Vec<StillHome>, Refusal> {
        let doubt = |why: String| Refusal { status: 503, code: "unavailable".into(), message: format!("can't tell what project {} is still home to ({why}): try again", project.name) };
        let (Some(ws), Some(access)) = (weak.upgrade(), access.upgrade()) else { return Err(doubt("this node is stopping".into())) };
        let apps_elsewhere = !on.on(Product::Apps) && apps_control::rotate::runs_on(&cluster).map_err(|e| doubt(e.to_string()))?;
        let asked = run.block_on(async { tokio::time::timeout(ANSWERED_IN, still_home_to(&ws, project, &api, &access, on, apps_elsewhere)).await });
        asked.unwrap_or_else(|_| Err("a product didn't answer in time".into())).map_err(doubt)
    });
    let (asked, left) = (ask.clone(), Arc::downgrade(workspace));
    workspace.asks_home(Box::new(move |project| asked(project)));
    workspace.before_delete(Box::new(move |d| {
        let here = ask(d.project)?;
        if here.is_empty() {
            return Ok(());
        }
        let named = |h: &StillHome| format!("{} {}", what(h.kind), h.name);
        let them = |n: usize| if n == 1 { "it" } else { "them" };
        // What no home was ever given is here by its card alone: who can neither delete nor move it
        // (an admin's database) isn't stuck with it.
        let Some(ws) = left.upgrade() else { return Err(Refusal { status: 503, code: "unavailable".into(), message: "this node is stopping: try again".into() }) };
        let mut cards = Vec::new();
        for h in here.iter().filter(|h| !matches!(h.kind, Kind::Service | Kind::McpUpstream)) {
            if ws.home_of(h.kind, &h.r#ref).map_err(|e| Refusal { status: 503, code: "unavailable".into(), message: e.to_string() })?.is_none() {
                cards.push(named(h));
            }
        }
        let off = match cards.len() {
            0 => String::new(),
            n => format!(". If you can do neither with {}, take {} off the canvas", cards.join(", "), them(n)),
        };
        let (all, them) = (here.iter().map(named).collect::<Vec<_>>().join(", "), them(here.len()));
        Err(Refusal { status: 409, code: "not_empty".into(), message: format!("project {} is still home to {}: delete {them}, or move {them} to another project, first{off}", d.project.name, all) })
    }));
}
