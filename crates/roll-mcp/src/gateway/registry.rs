//! The gateway's upstreams as a private MCP Registry (docs/mcp.md, "Private registry"): the
//! registry's API (`v0.1`, and `v0` with the same shapes) under `/v1/mcp/registry`, so an
//! organisation's clients (GitHub Copilot's "Registry only", VS Code's gallery) can be set to the
//! servers roll fronts for them.
//!
//! - **Only what the caller is allowed outright.** An upstream is an entry when it was reviewed
//!   and the caller's rules allow at least one of its pinned tools, prompts or resources without
//!   asking anyone ([`Reach::outright`]; the catalogue's `never_asks` rows, so the gate never holds
//!   a read): an unreviewed upstream, one whose pins are all hidden, and one the caller's rules
//!   don't reach or only ask about aren't there, and `{serverName}` for one of them is the
//!   registry's own 404.
//! - **roll is the remote.** An entry's only remote is roll's gateway narrowed to that upstream
//!   (`/v1/mcp?upstream=<name>`), never the upstream's own URL, and it has no header to fill in,
//!   no credential and no origin.
//! - **One version.** An upstream is what its last review pinned: its version moves with each
//!   review (`1.0.<reviewed at, unix seconds>`), and it's always the latest and `active`.

use super::{G, Reach, Upstream, blocking};
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use roll_access::upstreams::ItemKind;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// The registry API's versions served: the current one and the one before it, the same shapes.
const APIS: [&str; 2] = ["v0.1", "v0"];
/// Entries on a page when `limit` is left out, and at most.
const LIMIT: usize = 30;
const LIMIT_MAX: usize = 100;
/// The registry's own key for what it says of an entry.
const OFFICIAL: &str = "io.modelcontextprotocol.registry/official";
/// roll's key: which upstream an entry is (what rules name, and what the gate keeps a list by).
pub const META: &str = "sh.roll/upstream";
/// The registry's limit on a description.
const DESCRIPTION_MAX: usize = 100;

pub(super) fn routes() -> Router<Arc<super::Gateway>> {
    Router::new()
        .route("/v1/mcp/registry/{api}/servers", get(servers))
        .route("/v1/mcp/registry/{api}/servers/{name}/versions", get(versions))
        .route("/v1/mcp/registry/{api}/servers/{name}/versions/{version}", get(version))
}

/// One entry: its registry name, when it was last reviewed (ms), and the `ServerResponse`.
struct Entry {
    name: String,
    updated: i64,
    version: String,
    body: Value,
}

/// The reverse-DNS namespace of this roll's entries: its API's host, its labels reversed
/// (`api.roll.sh` is `sh.roll.api`), with anything the registry's names can't hold as `-`.
fn namespace(api_url: &str) -> String {
    let host = url::Url::parse(api_url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| "roll".into());
    let host: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '-' }).collect();
    host.split('.').filter(|l| !l.is_empty()).rev().collect::<Vec<_>>().join(".")
}

fn rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_default()
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// Every entry the caller reaches, by name.
async fn entries(g: &super::Gateway, ext: &Extensions) -> Result<Vec<Entry>, roll_access::Error> {
    // Never what the caller would have to ask for: an IDE polling the registry would make an
    // approval per poll, and the gate keeps only the entries allowed outright.
    let (a, reach) = (g.access.clone(), Reach::outright(g, ext));
    let (api, web) = (g.settings.api_url.trim_end_matches('/').to_string(), g.settings.web_url.trim_end_matches('/').to_string());
    let ns = namespace(&api);
    let mut out = blocking(move || {
        let (mut all_pins, mut all_items) = (a.pinned_all()?, a.pinned_items_all()?);
        let mut out = Vec::new();
        for up in a.upstreams()?.into_iter().filter(|u| reach.shows(u)) {
            let Some(reviewed) = up.reviewed_at else { continue };
            let tools = all_pins.remove(&up.id).unwrap_or_default().iter().filter(|p| reach.tool(&up, p)).count();
            let items = all_items.remove(&up.id).unwrap_or_default();
            let count = |kind: ItemKind| items.iter().filter(|i| i.kind == kind && reach.item(&up, i)).count();
            let (prompts, resources) = (count(ItemKind::Prompt), count(ItemKind::Resource));
            if tools + prompts + resources == 0 {
                continue;
            }
            out.push(entry(&up, reviewed, [tools, prompts, resources], &ns, &api, &web));
        }
        Ok(out)
    })
    .await?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn entry(up: &Upstream, reviewed: i64, [tools, prompts, resources]: [usize; 3], ns: &str, api: &str, web: &str) -> Entry {
    let name = format!("{ns}/{}", up.name);
    let version = format!("1.0.{}", reviewed.max(0) / 1000);
    let offers: Vec<String> = [(tools, "tool"), (prompts, "prompt"), (resources, "resource")].into_iter().filter(|(n, _)| *n > 0).map(|(n, one)| plural(n, one)).collect();
    let mut description = format!("{} through roll's MCP gateway: {}", up.name, offers.join(", "));
    description.truncate(DESCRIPTION_MAX);
    let body = json!({
        "server": {
            "name": name,
            "title": up.name,
            "description": description,
            "version": version,
            "websiteUrl": format!("{web}/dashboard/access?mcp={}", up.id),
            "remotes": [{ "type": "streamable-http", "url": format!("{api}/v1/mcp?upstream={}", up.name) }],
        },
        "_meta": {
            OFFICIAL: { "status": "active", "publishedAt": rfc3339(up.created_at), "updatedAt": rfc3339(reviewed), "isLatest": true },
            META: { "id": up.id, "project": up.project, "auth": up.auth },
        },
    });
    Entry { name, updated: reviewed, version, body }
}

/// The registry's error: `{"error": …}`.
fn error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({ "error": message }))).into_response()
}

fn unknown_api() -> Response {
    error(StatusCode::NOT_FOUND, "Not found")
}

fn list(entries: Vec<&Entry>, next: Option<&str>) -> Response {
    let mut metadata = json!({ "count": entries.len() });
    if let Some(n) = next {
        metadata["nextCursor"] = json!(n);
    }
    axum::Json(json!({ "servers": entries.into_iter().map(|e| e.body.clone()).collect::<Vec<_>>(), "metadata": metadata })).into_response()
}

/// `GET /v1/mcp/registry/{api}/servers?cursor=&limit=&search=&version=&updated_since=`: the
/// entries by name, a page at a time; `cursor` is the last name of the page before.
async fn servers(State(g): G, Path(api): Path<String>, Query(q): Query<HashMap<String, String>>, ext: Extensions) -> Response {
    if !APIS.contains(&api.as_str()) {
        return unknown_api();
    }
    let limit = match q.get("limit").map(|l| l.parse::<usize>()) {
        None => LIMIT,
        Some(Ok(n)) if (1..=LIMIT_MAX).contains(&n) => n,
        Some(_) => return error(StatusCode::BAD_REQUEST, &format!("limit is a whole number from 1 to {LIMIT_MAX}")),
    };
    let since = match q.get("updated_since").map(|s| chrono::DateTime::parse_from_rfc3339(s)) {
        None => None,
        Some(Ok(t)) => Some(t.timestamp_millis()),
        Some(Err(_)) => return error(StatusCode::BAD_REQUEST, "updated_since is an RFC 3339 time"),
    };
    let all = match entries(&g, &ext).await {
        Ok(e) => e,
        Err(e) => return e.into_response(),
    };
    let kept: Vec<&Entry> = all
        .iter()
        .filter(|e| q.get("cursor").is_none_or(|c| e.name.as_str() > c.as_str()))
        .filter(|e| q.get("search").is_none_or(|s| e.name.contains(s.as_str())))
        .filter(|e| q.get("version").is_none_or(|v| v == "latest" || *v == e.version))
        .filter(|e| since.is_none_or(|t| e.updated >= t))
        .collect();
    let more = kept.len() > limit;
    let page: Vec<&Entry> = kept.into_iter().take(limit).collect();
    let next = more.then(|| page.last().map(|e| e.name.clone())).flatten();
    list(page, next.as_deref())
}

/// The entry named `name`, if the caller reaches it.
async fn named(g: &super::Gateway, name: &str, ext: &Extensions) -> Result<Option<Entry>, roll_access::Error> {
    Ok(entries(g, ext).await?.into_iter().find(|e| e.name == name))
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Server not found")
}

/// `GET /v1/mcp/registry/{api}/servers/{name}/versions`: its one version.
async fn versions(State(g): G, Path((api, name)): Path<(String, String)>, ext: Extensions) -> Response {
    if !APIS.contains(&api.as_str()) {
        return unknown_api();
    }
    match named(&g, &name, &ext).await {
        Ok(Some(e)) => list(vec![&e], None),
        Ok(None) => not_found(),
        Err(e) => e.into_response(),
    }
}

/// `GET /v1/mcp/registry/{api}/servers/{name}/versions/{version}`: `latest`, or the version it is.
async fn version(State(g): G, Path((api, name, version)): Path<(String, String, String)>, ext: Extensions) -> Response {
    if !APIS.contains(&api.as_str()) {
        return unknown_api();
    }
    match named(&g, &name, &ext).await {
        Ok(Some(e)) if version == "latest" || version == e.version => axum::Json(e.body).into_response(),
        Ok(Some(_)) => error(StatusCode::NOT_FOUND, "Server version not found"),
        Ok(None) => not_found(),
        Err(e) => e.into_response(),
    }
}

