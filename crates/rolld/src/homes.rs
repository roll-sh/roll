//! A project that's still home to something isn't deleted (docs/workspace.md, "HTTP API"): it would go
//! on running, and costing, where nobody in the project finds it any more. Each product is asked when
//! somebody deletes, since the workspace keeps the home of a thing that's gone (its id is never given
//! out again). `GET /v1/workspace/projects/{id}/homes` answers the same list.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use roll_access::Access;
use roll_workspace::{Kind, Project, Refusal, StillHome, Workspace};
use serde_json::Value;

use crate::products::{Product, Products};

/// How long every product together has to answer; past it nobody knows, and the delete waits.
const ANSWERED_IN: Duration = Duration::from_secs(20);

/// The kinds whose every branch leaves its home behind when it's deleted (a preview's, a run's), and
/// where their product lists them: past [`ONE_BY_ONE`] of them in a project, they're looked for there.
const BY_LIST: [(Kind, &str); 2] = [(Kind::Redis, "/v1/redis/databases"), (Kind::Nosql, "/v1/nosql/databases")];

/// How many of one of [`BY_LIST`]'s kinds are asked about one by one: thousands aren't answered within
/// [`ANSWERED_IN`], and the project could never be deleted.
const ONE_BY_ONE: usize = 50;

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
        Kind::Ci => "repository's CI",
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
        Kind::Repo | Kind::Ci | Kind::Service | Kind::McpUpstream => return None,
    })
}

/// Its name, if the answer has it: one's own, or a list's (queues have no route for just one), where
/// what it goes by is its `ref`, or its name if it says none, or its id ([`BY_LIST`]).
fn named(kind: Kind, answer: &Value, id: &str) -> Option<String> {
    // Every deployment's own Tasks server: nobody made it or can delete it.
    if (kind, id) == (Kind::Tasks, "default") {
        return None;
    }
    let one = match answer {
        Value::Array(all) => all.iter().find(|v| v["ref"].as_str().or(v["name"].as_str()) == Some(id) || v["id"].as_str() == Some(id))?,
        one => one,
    };
    // Deleted, and there until it's purged only so that it can be undeleted: nobody has to wait for that.
    if matches!(kind, Kind::Sqlite | Kind::Mysql) && !one["deleted_ms"].is_null() {
        return None;
    }
    Some(one["name"].as_str().unwrap_or(id).to_string())
}

/// Whether a thing is there, by what its product answered: `listed`, where all of a kind are listed (then
/// [`named`] looks for it). `None`: nobody can tell.
fn there(listed: bool, status: StatusCode, answer: &Value) -> Option<bool> {
    match status {
        // The product says so, in words: a route that isn't there answers a bare 404, which tells
        // nothing about the thing. A list that says it is about another one, gone while it was read.
        StatusCode::NOT_FOUND if !listed && answer["error"].is_string() => Some(false),
        s if s.is_success() && (!listed || answer.is_array()) => Some(true),
        _ => None,
    }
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
    let lists: Vec<(Kind, &str)> = BY_LIST.into_iter().filter(|(kind, _)| things.iter().filter(|t| t.0 == *kind).count() > ONE_BY_ONE).collect();
    // A list is asked for once.
    let mut asked: HashMap<String, (StatusCode, Value)> = HashMap::new();
    for (kind, id, homed) in things {
        let Some((product, path)) = asks(kind, &id) else { continue };
        let list = lists.iter().find(|(k, _)| *k == kind).map(|(_, list)| list.to_string());
        let listed = list.is_some() || kind == Kind::Queue;
        let path = list.unwrap_or(path);
        let what = what(kind);
        if !on.on(product) {
            return Err(format!("this node doesn't run what has {what} {id}"));
        }
        let (status, answer) = match asked.entry(path) {
            Entry::Occupied(said) => said.into_mut(),
            Entry::Vacant(first) => {
                let said = api.call_async(Method::GET, first.key(), None).await.map_err(|e| e.to_string())?;
                first.insert(said)
            }
        };
        // A person's own search cluster stays theirs, whatever canvas it was on.
        if !homed && kind == Kind::Search && answer["owner"].is_string() {
            continue;
        }
        match there(listed, *status, answer) {
            Some(true) => here.extend(named(kind, answer, &id).map(|name| StillHome { kind, r#ref: id, name })),
            Some(false) => {}
            None => return Err(format!("{what} {id}: {status}")),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One thing's own 404 in words says it's gone; a list's never does, nor does a list that isn't one.
    #[test]
    fn only_a_things_own_answer_says_it_is_gone() {
        let gone = json!({ "error": "no Redis database rdb_1" });
        assert_eq!(there(false, StatusCode::NOT_FOUND, &gone), Some(false));
        assert_eq!(there(false, StatusCode::NOT_FOUND, &Value::Null), None, "a route that isn't there");
        assert_eq!(there(true, StatusCode::NOT_FOUND, &gone), None, "a list that fails");
        assert_eq!(there(true, StatusCode::OK, &gone), None, "a list that isn't one");
        assert_eq!((there(true, StatusCode::OK, &json!([])), there(false, StatusCode::OK, &json!({ "id": "rdb_1" }))), (Some(true), Some(true)));
        assert_eq!(there(false, StatusCode::SERVICE_UNAVAILABLE, &gone), None);
    }

    /// A roll sqlite or roll mysql database in the trash doesn't keep its project from being deleted.
    #[test]
    fn a_database_in_the_trash_is_nobodys_home() {
        for kind in [Kind::Sqlite, Kind::Mysql] {
            let one = |deleted: Value| named(kind, &json!({ "id": "x-1", "name": "shop", "deleted_ms": deleted }), "x-1");
            assert_eq!((one(Value::Null), one(json!(1))), (Some("shop".into()), None));
        }
    }
}
