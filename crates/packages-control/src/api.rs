//! `/v1/packages`: the dashboard's, `roll packages`' and MCP's API (docs/packages/http-api.md,
//! "Control API"). A private package a caller can't read is a 404; a manager-only route is a 403
//! to readers and a 404 to everyone else.

use crate::owners::{Caller, OwnerInfo, Perm, Subject};
use crate::registry::grant_caller;
use crate::store::{self, MAN_COLS, ManifestRow, PKG_COLS, PackageRow};
use crate::{Packages, TRASH_DAYS, day_of};
use axum::extract::{Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use oci_proto::manifest::{self, Descriptor, Platform};
use oci_proto::{Digest, names};
use roll_auth::scope::Action as Act;
use serde::Deserialize;
use code_sql::Value as Sql;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

type S = State<Arc<Packages>>;
const DAY_MS: i64 = 86_400_000;

pub fn router(pk: Arc<Packages>) -> Router {
    const P: &str = "/v1/packages/owners/{owner}/packages/{name}";
    Router::new()
        .route("/v1/packages", get(info))
        .route("/v1/packages/owners/{owner}", get(owner))
        .route("/v1/packages/owners/{owner}/packages", get(list))
        .route("/v1/packages/owners/{owner}/usage", get(usage))
        .route(P, get(get_package).patch(patch).delete(delete))
        .route(&format!("{P}/retention"), put(retention))
        .route(&format!("{P}/restore"), post(restore))
        .route(&format!("{P}/versions"), get(versions))
        .route(&format!("{P}/versions/{{digest}}"), get(version).delete(delete_version))
        .route(&format!("{P}/tags"), get(tags))
        .route(&format!("{P}/tags/{{tag}}"), axum::routing::delete(untag))
        .route(&format!("{P}/pulls"), get(pulls))
        .route("/v1/packages/repos/{owner}/{repo}", get(for_repo))
        .with_state(pk)
}

// ── errors ──

/// Status, message, code, and a renamed owner's `(new name, location)`.
pub(crate) struct ApiError(StatusCode, String, Option<&'static str>, Option<(String, String)>);

impl ApiError {
    fn new(status: StatusCode, msg: impl Into<String>) -> ApiError {
        ApiError(status, msg.into(), None, None)
    }
    fn code(status: StatusCode, code: &'static str, msg: impl Into<String>) -> ApiError {
        ApiError(status, msg.into(), Some(code), None)
    }
    fn invalid(msg: impl Into<String>) -> ApiError {
        ApiError::code(StatusCode::BAD_REQUEST, "invalid", msg)
    }
    fn not_found() -> ApiError {
        ApiError::new(StatusCode::NOT_FOUND, "no such package")
    }
    fn forbidden() -> ApiError {
        ApiError::new(StatusCode::FORBIDDEN, "only the owner's managers can do that")
    }
    fn unavailable(e: impl std::fmt::Display) -> ApiError {
        tracing::warn!(error = %e, "packages: a request failed");
        ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "roll packages couldn't answer just now; try again")
    }
}

impl From<code_sql::Error> for ApiError {
    fn from(e: code_sql::Error) -> ApiError {
        match e.callers_mistake() {
            Some(why) => ApiError::invalid(why),
            None => ApiError::unavailable(e),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.1 });
        if let Some(c) = self.2 {
            body["code"] = json!(c);
        }
        if let Some((new, _)) = &self.3 {
            body["redirect"] = json!(new);
        }
        let mut r = (self.0, Json(body)).into_response();
        if let Some((_, loc)) = &self.3
            && let Ok(v) = HeaderValue::from_str(loc)
        {
            r.headers_mut().insert(header::LOCATION, v);
        }
        r
    }
}

type R<T> = Result<T, ApiError>;

/// A package's or a version's kinds (`?kind=`).
pub const KINDS: &[&str] = &["container", "helm", "wasm", "artifact"];
/// `?visibility=` on a list.
pub const VISIBILITIES: &[&str] = &["public", "private"];
/// `?sort=` on a list.
pub const SORTS: &[&str] = &["updated", "name", "pulls"];

// ── who's asking ──

/// The caller of a control request: a grant the gate decided, a session, a bearer packages'
/// credentials know (owner tokens, the operator's), or nobody.
pub(crate) async fn caller(pk: &Packages, headers: &HeaderMap, ext: &axum::http::Extensions) -> R<Caller> {
    if let Some(c) = grant_caller(ext) {
        return Ok(c);
    }
    let bearer = roll_auth::bearer(headers).map(str::to_string);
    if bearer.is_none()
        && let Some(p) = ext.get::<roll_auth::SignedIn>()
    {
        return Ok(if p.admin || roll_auth::Operator::on(ext) {
            Caller::operator(None)
        } else {
            Caller { subject: Subject::Person(p.clone()), grant: None, handle: None, internal: false }
        });
    }
    if bearer.is_none() && roll_auth::Operator::on(ext) {
        return Ok(Caller::operator(None));
    }
    match pk.credentials.authenticate(bearer.as_deref()).await.map_err(ApiError::unavailable)? {
        Some(c) => Ok(c),
        None if bearer.is_some() => Err(ApiError::new(StatusCode::UNAUTHORIZED, "that token doesn't work (anymore)")),
        None => Ok(Caller::anonymous()),
    }
}

async fn who(pk: &Packages, parts: &Parts) -> R<Caller> {
    caller(pk, &parts.headers, &parts.extensions).await
}

/// The owner a path names, or its answer: 308 to a renamed owner's new name, else 404.
fn find_owner(pk: &Packages, name: &str, path: &str) -> R<OwnerInfo> {
    if let Some(o) = pk.owners.owner(name).map_err(ApiError::unavailable)? {
        return Ok(o);
    }
    if let Some(new) = pk.owners.moved(name).map_err(ApiError::unavailable)? {
        // Owner names are plain ([a-z0-9-]): the path holds the old one as is.
        let to = path.replacen(&format!("/{name}"), &format!("/{new}"), 1);
        return Err(ApiError(StatusCode::PERMANENT_REDIRECT, format!("{name} is now {new}"), None, Some((new, to))));
    }
    Err(ApiError::new(StatusCode::NOT_FOUND, "no such owner"))
}

/// A package a route names, with the caller's permission on its owner.
struct Found {
    owner: OwnerInfo,
    p: PackageRow,
    full: String,
    perm: Perm,
}

async fn found(pk: &Packages, c: &Caller, owner: &str, name: &str, path: &str) -> R<Found> {
    if !names::valid_package_name(name) {
        return Err(ApiError::not_found());
    }
    let o = find_owner(pk, owner, path)?;
    let p = pk.db.read(|c| store::package(c, &o.id, name))?.ok_or_else(ApiError::not_found)?;
    let perm = pk.perm(c, &o.id).await.map_err(ApiError::unavailable)?;
    Ok(Found { full: format!("{}/{}", o.name, p.name), owner: o, p, perm })
}

impl Found {
    fn can(&self, pk: &Packages, c: &Caller, a: Act) -> bool {
        pk.may_with(c, self.perm, &self.full, Some(&self.p), a)
    }

    /// A reader's route: published and out of the trash, or a manager's look at the trash.
    fn read(&self, pk: &Packages, c: &Caller) -> R<()> {
        let live = self.p.deleted_at.is_none() && self.p.published_at.is_some();
        if (live && self.can(pk, c, Act::Read)) || (self.p.deleted_at.is_some() && self.can(pk, c, Act::Admin)) {
            return Ok(());
        }
        Err(ApiError::not_found())
    }

    /// A manager's route (`a`: the catalogue's action): 403 to readers, 404 to the rest.
    fn manage(&self, pk: &Packages, c: &Caller, a: Act) -> R<()> {
        if !is_agent(c) && self.can(pk, c, a) {
            return Ok(());
        }
        if self.p.published_at.is_some() && self.p.deleted_at.is_none() && self.can(pk, c, Act::Read) {
            return Err(ApiError::forbidden());
        }
        Err(ApiError::not_found())
    }

    fn live(&self) -> R<()> {
        if self.p.deleted_at.is_some() {
            return Err(ApiError::code(StatusCode::CONFLICT, "in_trash", "this package is in the trash: restore it first"));
        }
        Ok(())
    }
}

/// An agent's token works code but never manages the owner (`Code::manages`).
fn is_agent(c: &Caller) -> bool {
    matches!(&c.subject, Subject::OwnerToken { token, .. } if token.starts_with("agent:"))
}

fn can_manage(pk: &Packages, c: &Caller, perm: Perm, full: &str, p: Option<&PackageRow>) -> bool {
    !is_agent(c) && pk.may_with(c, perm, full, p, Act::Admin)
}

/// A manager of the owner's packages as a whole (its usage, the trash): a grant needs a rule for
/// every package.
fn owner_manager(c: &Caller, perm: Perm) -> bool {
    use roll_auth::scope::{Outcome, Target};
    !is_agent(c) && perm >= Perm::Admin && c.grant.as_ref().is_none_or(|g| g.scope.outcome(&Target::Product { product: "packages".into() }, Act::Admin) == Outcome::Allow)
}

// ── shapes ──

fn identity(json_text: &str) -> Value {
    serde_json::from_str::<Value>(json_text).ok().filter(|v| v.get("kind").is_some()).unwrap_or_else(|| json!({ "kind": "roll", "name": "roll" }))
}

fn platforms(text: &str) -> Vec<Platform> {
    serde_json::from_str(text).unwrap_or_default()
}

fn annotations(text: &str) -> BTreeMap<String, String> {
    serde_json::from_str(text).unwrap_or_default()
}

fn pull_command(pk: &Packages, kind: &str, full: &str, reference: Option<&str>) -> String {
    let image = format!("{}/{full}", pk.config.host());
    let at = |r: &str| if r.starts_with("sha256:") { format!("{image}@{r}") } else { format!("{image}:{r}") };
    match (kind, reference) {
        ("helm", Some(r)) if r.starts_with("sha256:") => format!("helm pull oci://{image}@{r}"),
        ("helm", Some(r)) => format!("helm pull oci://{image} --version {r}"),
        ("helm", None) => format!("helm pull oci://{image}"),
        ("container", r) => format!("docker pull {}", r.map_or(image.clone(), at)),
        (_, r) => format!("oras pull {}", r.map_or(image.clone(), at)),
    }
}

struct Stats {
    latest: Option<(String, String, i64)>,
    latest_platforms: String,
    latest_description: Option<String>,
    tags: i64,
    versions: i64,
    size: i64,
    pulls: i64,
    pulls_30d: i64,
}

/// What isn't a version: an index's child or a referrer.
const NOT_VERSION: &str = "m.subject IS NULL AND NOT EXISTS (SELECT 1 FROM manifest_refs r WHERE r.package_id = m.package_id AND r.child = m.digest AND r.role = 'manifest')";

fn stats(pk: &Packages, p: &PackageRow) -> R<Stats> {
    let since = day_of(pk.now() - 29 * DAY_MS);
    Ok(pk.db.read(|c| {
        let latest: Option<(String, String, i64, String, String)> = c
            .query_row("SELECT t.tag, t.digest, m.pushed_at, m.platforms, m.annotations FROM tags t JOIN manifests m ON m.package_id = t.package_id AND m.digest = t.digest WHERE t.package_id = ? ORDER BY m.pushed_at DESC, t.updated_at DESC, t.tag LIMIT 1", [&p.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .optional()?;
        let tags: i64 = c.query_row("SELECT COUNT(*) FROM tags WHERE package_id = ?", [&p.id], |r| r.get(0))?;
        let versions: i64 = c.query_row(&format!("SELECT COUNT(*) FROM manifests m WHERE m.package_id = ? AND {NOT_VERSION}"), [&p.id], |r| r.get(0))?;
        let size: i64 = c.query_row("SELECT COALESCE(SUM(b.size), 0) FROM package_blobs l JOIN blobs b ON b.digest = l.digest WHERE l.package_id = ?", [&p.id], |r| r.get(0))?;
        let pulls: i64 = c.query_row("SELECT COALESCE(SUM(pulls), 0) FROM pulls_daily WHERE package_id = ?", [&p.id], |r| r.get(0))?;
        let pulls_30d: i64 = c.query_row("SELECT COALESCE(SUM(pulls), 0) FROM pulls_daily WHERE package_id = ? AND day >= ?", [&p.id, &since], |r| r.get(0))?;
        let (latest, latest_platforms, latest_description) = match latest {
            Some((t, d, at, pl, an)) => (Some((t, d, at)), pl, annotations(&an).remove("org.opencontainers.image.description")),
            None => (None, "[]".to_string(), None),
        };
        Ok::<_, code_sql::Error>(Stats { latest, latest_platforms, latest_description, tags, versions, size, pulls, pulls_30d })
    })?)
}

fn summary(pk: &Packages, owner: &OwnerInfo, p: &PackageRow, c: &Caller, perm: Perm, s: &Stats) -> Value {
    let full = format!("{}/{}", owner.name, p.name);
    let repo = p.repo_id.as_ref().and_then(|id| pk.owners.repo_by_id(id).ok().flatten()).filter(|r| r.public || pk.may_with(c, perm, &full, None, Act::Read) && repo_grant_allows(c, &r.full_name, Act::Read));
    json!({
        "id": p.id,
        "owner": owner.name,
        "name": p.name,
        "full_name": full,
        "image": format!("{}/{full}", pk.config.host()),
        "kind": p.kind,
        "visibility": pk.effective_visibility(p),
        "follows_repo": p.follows_repo,
        "repo": repo.map(|r| json!({ "full_name": r.full_name, "visibility": if r.public { "public" } else { "private" } })),
        "description": p.description.clone().or_else(|| s.latest_description.clone()),
        "latest": s.latest.as_ref().map(|(t, d, at)| json!({ "tag": t, "digest": d, "pushed_at": at })),
        "tags": s.tags,
        "versions": s.versions,
        "size_bytes": s.size,
        "pulls": s.pulls,
        "pulls_30d": s.pulls_30d,
        "created_at": p.created_at,
        "updated_at": p.updated_at,
        "deleted_at": p.deleted_at,
        "purge_at": p.deleted_at.map(|d| d + TRASH_DAYS * DAY_MS),
    })
}

fn repo_grant_allows(c: &Caller, repo_full: &str, a: Act) -> bool {
    match &c.grant {
        None => true,
        Some(g) => g.allows(&roll_auth::scope::Resource { product: "code".into(), id: Some(repo_full.to_string()), ..Default::default() }, a) == roll_auth::scope::Outcome::Allow,
    }
}

fn package_json(pk: &Packages, f: &Found, c: &Caller) -> R<Value> {
    let s = stats(pk, &f.p)?;
    let mut v = summary(pk, &f.owner, &f.p, c, f.perm, &s);
    v["visibility_set"] = json!(if f.p.visibility == "public" { "public" } else { "private" });
    v["description_set"] = json!(f.p.description);
    v["retention"] = json!({ "untagged_days": f.p.untagged_days });
    v["pull_command"] = json!(pull_command(pk, &f.p.kind, &f.full, s.latest.as_ref().map(|l| l.0.as_str())));
    v["platforms"] = json!(platforms(&s.latest_platforms));
    let live = f.p.deleted_at.is_none();
    v["viewer"] = json!({ "can_write": live && f.can(pk, c, Act::Write), "can_manage": can_manage(pk, c, f.perm, &f.full, Some(&f.p)) });
    Ok(v)
}

fn version_json(pk: &Packages, package_id: &str, m: &ManifestRow) -> R<Value> {
    let (tags, referrers): (Vec<String>, Vec<(Option<String>, i64)>) = pk.db.read(|c| {
        let t = c.query("SELECT tag FROM tags WHERE package_id = ? AND digest = ? ORDER BY tag", [package_id, &m.digest], |r| r.get(0))?;
        let r = c.query("SELECT artifact_type, COUNT(*) FROM manifests WHERE package_id = ? AND subject = ? GROUP BY artifact_type ORDER BY artifact_type", [package_id, &m.digest], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok::<_, code_sql::Error>((t, r))
    })?;
    Ok(json!({
        "digest": m.digest,
        "media_type": m.media_type,
        "artifact_type": m.artifact_type,
        "kind": m.kind,
        "tags": tags,
        "size_bytes": m.total_size,
        "platforms": platforms(&m.platforms),
        "annotations": annotations(&m.annotations),
        "pushed_at": m.pushed_at,
        "pushed_by": identity(&m.pushed_by),
        "pulls": m.pulls,
        "last_pulled_at": m.last_pulled_at,
        "referrers": referrers.into_iter().map(|(t, n)| json!({ "artifact_type": t.unwrap_or_default(), "count": n })).collect::<Vec<_>>(),
    }))
}

fn descriptor_json(d: &Descriptor) -> Value {
    let mut v = json!({ "media_type": d.media_type, "digest": d.digest.as_str(), "size": d.size });
    if let Some(a) = &d.artifact_type {
        v["artifact_type"] = json!(a);
    }
    if let Some(p) = &d.platform {
        v["platform"] = json!(p);
    }
    if !d.annotations.is_empty() {
        v["annotations"] = json!(d.annotations);
    }
    v
}

// ── paging ──

#[derive(Deserialize, Default)]
struct Page {
    limit: Option<String>,
    after: Option<String>,
}

impl Page {
    fn limit(&self) -> R<i64> {
        match self.limit.as_deref() {
            None | Some("") => Ok(50),
            Some(s) => s.parse::<i64>().ok().filter(|n| (1..=200).contains(n)).ok_or_else(|| ApiError::invalid("limit is 1–200")),
        }
    }
}

fn paged(rows: Vec<Value>, next: Option<String>) -> Response {
    let mut r = Json(rows).into_response();
    if let Some(n) = next
        && let Ok(v) = HeaderValue::from_str(&n)
    {
        r.headers_mut().insert("x-roll-next-after", v);
    }
    r
}

fn days_param(v: Option<&str>, max: i64) -> R<i64> {
    match v {
        None | Some("") => Ok(30),
        Some(s) => s.parse::<i64>().ok().filter(|n| (1..=max).contains(n)).ok_or_else(|| ApiError::invalid(format!("days is 1–{max}"))),
    }
}

// ── routes ──

async fn info(State(pk): S) -> Json<Value> {
    Json(json!({
        "host": pk.config.host(),
        "url": pk.config.url,
        "realm": pk.config.realm(),
        "data_url": pk.config.data_url,
        "limits": { "max_blob_bytes": pk.config.max_blob_bytes, "max_manifest_bytes": oci_proto::MAX_MANIFEST_BYTES, "trash_days": TRASH_DAYS },
    }))
}

async fn owner(State(pk): S, Path(owner): Path<String>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let o = find_owner(&pk, &owner, parts.uri.path())?;
    let perm = pk.perm(&c, &o.id).await.map_err(ApiError::unavailable)?;
    let rows: Vec<PackageRow> = pk.db.read(|x| x.query(&format!("SELECT {PKG_COLS} FROM packages WHERE owner_id = ? AND deleted_at IS NULL AND published_at IS NOT NULL"), [&o.id], store::pkg_row))?;
    let n = rows.iter().filter(|p| pk.may_with(&c, perm, &format!("{}/{}", o.name, p.name), Some(p), Act::Read)).count();
    let manage = owner_manager(&c, perm);
    let stored = if manage { Some(pk.db.read(|x| crate::jobs::stored_now(x, &o.id))?) } else { None };
    Ok(Json(json!({ "owner": o.name, "kind": o.kind, "packages": n, "stored_bytes": stored, "can_manage": manage })))
}

#[derive(Deserialize, Default)]
struct ListQuery {
    q: Option<String>,
    kind: Option<String>,
    visibility: Option<String>,
    sort: Option<String>,
    deleted: Option<String>,
    #[serde(flatten)]
    page: Page,
}

async fn list(State(pk): S, Path(owner): Path<String>, Query(q): Query<ListQuery>, parts: Parts) -> R<Response> {
    let c = who(&pk, &parts).await?;
    let o = find_owner(&pk, &owner, parts.uri.path())?;
    let perm = pk.perm(&c, &o.id).await.map_err(ApiError::unavailable)?;
    let limit = q.page.limit()?;
    let trash = match q.deleted.as_deref() {
        None | Some("") | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(ApiError::invalid("deleted is true or false")),
    };
    if trash && !owner_manager(&c, perm) {
        return Err(ApiError::forbidden());
    }
    if let Some(k) = q.kind.as_deref().filter(|k| !k.is_empty())
        && !KINDS.contains(&k)
    {
        return Err(ApiError::invalid("kind is container, helm, wasm or artifact"));
    }
    let visibility = match q.visibility.as_deref() {
        None | Some("") => None,
        Some(v) if VISIBILITIES.contains(&v) => Some(v.to_string()),
        Some(_) => return Err(ApiError::invalid("visibility is public or private")),
    };
    let sort = q.sort.as_deref().filter(|s| !s.is_empty()).unwrap_or("updated");
    if !SORTS.contains(&sort) {
        return Err(ApiError::invalid("sort is updated, name or pulls"));
    }
    let mut sql = format!("SELECT {PKG_COLS}, tp FROM (SELECT {PKG_COLS}, (SELECT COALESCE(SUM(d.pulls), 0) FROM pulls_daily d WHERE d.package_id = packages.id) AS tp FROM packages WHERE owner_id = ?) x WHERE ");
    let mut args: Vec<Sql> = vec![Sql::Text(o.id.clone())];
    sql.push_str(if trash { "deleted_at IS NOT NULL" } else { "deleted_at IS NULL AND published_at IS NOT NULL" });
    if let Some(k) = q.kind.as_deref().filter(|k| !k.is_empty()) {
        sql.push_str(" AND kind = ?");
        args.push(Sql::Text(k.to_string()));
    }
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let pat = format!("%{}%", text.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        sql.push_str(" AND (LOWER(name) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(description, '')) LIKE ? ESCAPE '\\')");
        args.push(Sql::Text(pat.clone()));
        args.push(Sql::Text(pat));
    }
    // The cursor: the sort's key and the id.
    if let Some(after) = q.page.after.as_deref().filter(|a| !a.is_empty()) {
        let bad = || ApiError::invalid("after is a cursor from X-Roll-Next-After");
        match sort {
            "name" => {
                sql.push_str(" AND name > ?");
                args.push(Sql::Text(after.to_string()));
            }
            _ => {
                let (k, id) = after.split_once('_').ok_or_else(bad)?;
                let k: i64 = k.parse().map_err(|_| bad())?;
                let col = if sort == "pulls" { "tp" } else { "updated_at" };
                sql.push_str(&format!(" AND ({col} < ? OR ({col} = ? AND id < ?))"));
                args.extend([Sql::Int(k), Sql::Int(k), Sql::Text(format!("pkg_{}", id.trim_start_matches("pkg_")))]);
            }
        }
    }
    sql.push_str(match sort {
        "name" => " ORDER BY name",
        "pulls" => " ORDER BY tp DESC, id DESC",
        _ => " ORDER BY updated_at DESC, id DESC",
    });
    sql.push_str(" LIMIT ?");
    args.push(Sql::Int(limit + 1));
    let rows: Vec<(PackageRow, i64)> = pk.db.read(|x| x.query(&sql, args.as_slice(), |r| Ok((store::pkg_row(r)?, r.get(17)?))))?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<(PackageRow, i64)> = rows.into_iter().take(limit as usize).collect();
    let next = more.then(|| rows.last()).flatten().map(|(p, tp)| match sort {
        "name" => p.name.clone(),
        "pulls" => format!("{tp}_{}", p.id),
        _ => format!("{}_{}", p.updated_at, p.id),
    });
    let mut out = Vec::new();
    for (p, _) in rows {
        let full = format!("{}/{}", o.name, p.name);
        let ok = if trash { pk.may_with(&c, perm, &full, Some(&p), Act::Admin) } else { pk.may_with(&c, perm, &full, Some(&p), Act::Read) };
        if !ok || visibility.as_deref().is_some_and(|v| v != pk.effective_visibility(&p)) {
            continue;
        }
        let s = stats(&pk, &p)?;
        out.push(summary(&pk, &o, &p, &c, perm, &s));
    }
    Ok(paged(out, next))
}

#[derive(Deserialize, Default)]
struct DaysQuery {
    days: Option<String>,
}

async fn usage(State(pk): S, Path(owner): Path<String>, Query(q): Query<DaysQuery>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let o = find_owner(&pk, &owner, parts.uri.path())?;
    let perm = pk.perm(&c, &o.id).await.map_err(ApiError::unavailable)?;
    if !owner_manager(&c, perm) {
        return Err(if perm >= Perm::Read { ApiError::forbidden() } else { ApiError::new(StatusCode::NOT_FOUND, "no such owner") });
    }
    let days = days_param(q.days.as_deref(), 90)?;
    let now = pk.now();
    let start = now - now.rem_euclid(DAY_MS) - (days - 1) * DAY_MS;
    let (stored, hourly, egress) = pk.db.read(|x| {
        let s = crate::jobs::stored_now(x, &o.id)?;
        let h: Vec<(i64, i64)> = x.query("SELECT hour, bytes FROM stored_hourly WHERE owner_id = ? AND hour >= ?", params![o.id, start], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let e: Vec<(i64, i64, i64)> = x.query("SELECT hour, bytes, internal_bytes FROM egress_hourly WHERE owner_id = ? AND hour >= ?", params![o.id, start], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok::<_, code_sql::Error>((s, h, e))
    })?;
    let mut by_day: BTreeMap<String, (i64, i64, i64, i64)> = BTreeMap::new();
    for i in 0..days {
        by_day.insert(day_of(start + i * DAY_MS), (0, 0, 0, 0));
    }
    for (h, b) in hourly {
        let e = by_day.entry(day_of(h)).or_default();
        e.0 += b;
        e.1 += 1;
    }
    for (h, b, i) in egress {
        let e = by_day.entry(day_of(h)).or_default();
        e.2 += b;
        e.3 += i;
    }
    let days: Vec<Value> = by_day.into_iter().map(|(day, (sum, n, eg, int))| json!({ "day": day, "stored_bytes": if n > 0 { sum / n } else { 0 }, "egress_bytes": eg, "internal_bytes": int })).collect();
    Ok(Json(json!({ "stored_bytes": stored, "days": days })))
}

async fn get_package(State(pk): S, Path((owner, name)): Path<(String, String)>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.read(&pk, &c)?;
    Ok(Json(package_json(&pk, &f, &c)?))
}

/// `null` and absent apart.
fn double<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    visibility: Option<String>,
    follows_repo: Option<bool>,
    #[serde(default, deserialize_with = "double")]
    repo: Option<Option<String>>,
    #[serde(default, deserialize_with = "double")]
    description: Option<Option<String>>,
}

fn body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> R<T> {
    serde_json::from_slice(bytes).map_err(|e| ApiError::invalid(format!("the body doesn't parse: {e}")))
}

async fn patch(State(pk): S, Path((owner, name)): Path<(String, String)>, parts: Parts, raw: bytes::Bytes) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.manage(&pk, &c, Act::Admin)?;
    f.live()?;
    let p: Patch = body(&raw)?;
    if let Some(v) = &p.visibility
        && v != "public"
        && v != "private"
    {
        return Err(ApiError::invalid("visibility is public or private"));
    }
    if let Some(Some(d)) = &p.description
        && d.chars().count() > 4000
    {
        return Err(ApiError::invalid("description is at most 4000 characters"));
    }
    // The repo, when one is named: the package's own owner's, and the caller may write it now.
    let repo: Option<Option<String>> = match &p.repo {
        None => None,
        Some(None) => Some(None),
        Some(Some(r)) => {
            let (o, n) = r.split_once('/').unwrap_or((&f.owner.name, r));
            if !o.eq_ignore_ascii_case(&f.owner.name) {
                return Err(ApiError::code(StatusCode::CONFLICT, "repo_not_owned", "a package links only its own owner's repos"));
            }
            let info = pk.owners.repo(&f.owner.id, n).map_err(ApiError::unavailable)?.ok_or_else(|| ApiError::invalid(format!("{}/{n} isn't a repo", f.owner.name)))?;
            if f.perm < Perm::Write || !repo_grant_allows(&c, &info.full_name, Act::Write) {
                return Err(ApiError::new(StatusCode::FORBIDDEN, "linking needs write on the repo"));
            }
            Some(Some(info.id))
        }
    };
    let by = serde_json::to_string(&c.identity()).unwrap_or_default();
    let now = pk.now();
    let id = f.p.id.clone();
    let outcome = pk.db.write(|x| {
        let Some(cur) = store::package_by_id(x, &id)? else { return Ok(Err(ApiError::not_found())) };
        if cur.deleted_at.is_some() {
            return Ok(Err(ApiError::code(StatusCode::CONFLICT, "in_trash", "this package is in the trash: restore it first")));
        }
        let mut repo_id = cur.repo_id.clone();
        let mut follows = cur.follows_repo;
        let mut visibility = cur.visibility.clone();
        match &repo {
            Some(None) => {
                repo_id = None;
                follows = false;
                visibility = "private".into();
            }
            Some(Some(r)) => repo_id = Some(r.clone()),
            None => {}
        }
        if let Some(v) = &p.visibility {
            visibility = v.clone();
        }
        if let Some(fr) = p.follows_repo {
            if fr && repo_id.is_none() {
                return Ok(Err(ApiError::code(StatusCode::CONFLICT, "not_linked", "following a repo needs a linked repo")));
            }
            follows = fr;
        }
        let description = match &p.description {
            Some(d) => d.clone(),
            None => cur.description.clone(),
        };
        let relinked = repo.as_ref().is_some_and(|r| r.as_ref() != cur.repo_id.as_ref());
        x.execute(
            "UPDATE packages SET visibility = ?, follows_repo = ?, repo_id = ?, description = ?, linked_by = CASE WHEN ? THEN ? ELSE linked_by END, linked_at = CASE WHEN ? THEN ? ELSE linked_at END WHERE id = ?",
            params![visibility, follows, repo_id, description, relinked, by, relinked, now, id],
        )?;
        Ok::<_, code_sql::Error>(Ok(()))
    })?;
    outcome?;
    tracing::info!(package = %f.full, by = %by, "packages: settings changed");
    let f = found(&pk, &c, &owner, &name, "").await?;
    Ok(Json(package_json(&pk, &f, &c)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionBody {
    untagged_days: Option<i64>,
}

async fn retention(State(pk): S, Path((owner, name)): Path<(String, String)>, parts: Parts, raw: bytes::Bytes) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.manage(&pk, &c, Act::Admin)?;
    f.live()?;
    let b: RetentionBody = body(&raw)?;
    if b.untagged_days.is_some_and(|d| !(1..=3650).contains(&d)) {
        return Err(ApiError::invalid("untagged_days is 1–3650, or null to keep every version"));
    }
    pk.db.write(|x| x.execute("UPDATE packages SET untagged_days = ? WHERE id = ?", params![b.untagged_days, f.p.id]))?;
    Ok(Json(json!({ "untagged_days": b.untagged_days })))
}

async fn delete(State(pk): S, Path((owner, name)): Path<(String, String)>, parts: Parts) -> R<StatusCode> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.manage(&pk, &c, Act::Delete)?;
    f.live()?;
    let by = serde_json::to_string(&c.identity()).unwrap_or_default();
    let now = pk.now();
    pk.db.write(|x| x.execute("UPDATE packages SET deleted_at = ?, deleted_by = ? WHERE id = ? AND deleted_at IS NULL", params![now, by, f.p.id]))?;
    tracing::info!(package = %f.full, by = %by, "packages: package moved to the trash");
    Ok(StatusCode::NO_CONTENT)
}

async fn restore(State(pk): S, Path((owner, name)): Path<(String, String)>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    if !can_manage(&pk, &c, f.perm, &f.full, Some(&f.p)) {
        f.manage(&pk, &c, Act::Admin)?;
    }
    if f.p.deleted_at.is_none() {
        return Err(ApiError::code(StatusCode::CONFLICT, "not_in_trash", "this package isn't in the trash"));
    }
    pk.db.write(|x| x.execute("UPDATE packages SET deleted_at = NULL, deleted_by = NULL WHERE id = ?", [&f.p.id]))?;
    let f = found(&pk, &c, &owner, &name, "").await?;
    Ok(Json(package_json(&pk, &f, &c)?))
}

#[derive(Deserialize, Default)]
struct VersionsQuery {
    tagged: Option<String>,
    kind: Option<String>,
    #[serde(flatten)]
    page: Page,
}

async fn versions(State(pk): S, Path((owner, name)): Path<(String, String)>, Query(q): Query<VersionsQuery>, parts: Parts) -> R<Response> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.read(&pk, &c)?;
    let limit = q.page.limit()?;
    let mut sql = format!("SELECT {} FROM manifests m WHERE m.package_id = ? AND {NOT_VERSION}", MAN_COLS.split(", ").map(|c| format!("m.{c}")).collect::<Vec<_>>().join(", "));
    let mut args: Vec<Sql> = vec![Sql::Text(f.p.id.clone())];
    match q.tagged.as_deref() {
        None | Some("") => {}
        Some("true") => sql.push_str(" AND EXISTS (SELECT 1 FROM tags t WHERE t.package_id = m.package_id AND t.digest = m.digest)"),
        Some("false") => sql.push_str(" AND NOT EXISTS (SELECT 1 FROM tags t WHERE t.package_id = m.package_id AND t.digest = m.digest)"),
        Some(_) => return Err(ApiError::invalid("tagged is true or false")),
    }
    if let Some(k) = q.kind.as_deref().filter(|k| !k.is_empty()) {
        if !KINDS.contains(&k) {
            return Err(ApiError::invalid("kind is container, helm, wasm or artifact"));
        }
        sql.push_str(" AND m.kind = ?");
        args.push(Sql::Text(k.to_string()));
    }
    if let Some(after) = q.page.after.as_deref().filter(|a| !a.is_empty()) {
        let (at, d) = after.split_once('_').and_then(|(a, d)| Some((a.parse::<i64>().ok()?, d))).ok_or_else(|| ApiError::invalid("after is a cursor from X-Roll-Next-After"))?;
        sql.push_str(" AND (m.pushed_at < ? OR (m.pushed_at = ? AND m.digest < ?))");
        args.extend([Sql::Int(at), Sql::Int(at), Sql::Text(d.to_string())]);
    }
    sql.push_str(" ORDER BY m.pushed_at DESC, m.digest DESC LIMIT ?");
    args.push(Sql::Int(limit + 1));
    let rows: Vec<ManifestRow> = pk.db.read(|x| x.query(&sql, args.as_slice(), store::man_row))?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<ManifestRow> = rows.into_iter().take(limit as usize).collect();
    let next = more.then(|| rows.last()).flatten().map(|m| format!("{}_{}", m.pushed_at, m.digest));
    let out = rows.iter().map(|m| version_json(&pk, &f.p.id, m)).collect::<R<Vec<_>>>()?;
    Ok(paged(out, next))
}

fn digest_param(d: &str) -> R<Digest> {
    Digest::parse(d).map_err(|_| ApiError::invalid("digest is sha256:<64 hex>"))
}

async fn version(State(pk): S, Path((owner, name, digest)): Path<(String, String, String)>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.read(&pk, &c)?;
    let d = digest_param(&digest)?;
    let m = pk.db.read(|x| store::manifest(x, &f.p.id, d.as_str()))?.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such version"))?;
    let mut v = version_json(&pk, &f.p.id, &m)?;
    let (key, parents, referrers): (Option<(String, i64)>, Vec<String>, Vec<ManifestRow>) = pk.db.read(|x| {
        let k = store::linked_blob(x, &f.p.id, &m.digest)?;
        let p = x.query("SELECT manifest FROM manifest_refs WHERE package_id = ? AND child = ? AND role = 'manifest' ORDER BY manifest", [&f.p.id, &m.digest], |r| r.get(0))?;
        let r = x.query(&format!("SELECT {MAN_COLS} FROM manifests WHERE package_id = ? AND subject = ? ORDER BY pushed_at DESC LIMIT 100"), [&f.p.id, &m.digest], store::man_row)?;
        Ok::<_, code_sql::Error>((k, p, r))
    })?;
    let parsed = match key {
        Some((k, _)) => pk.objects.get(&k).await.map_err(ApiError::unavailable)?.and_then(|b| manifest::parse(&b, Some(&m.media_type), u64::MAX).ok()),
        None => None,
    };
    v["subject"] = json!(m.subject);
    v["config"] = parsed.as_ref().and_then(|p| p.config()).map(descriptor_json).unwrap_or(Value::Null);
    v["layers"] = json!(parsed.as_ref().map(|p| p.layers().iter().map(descriptor_json).collect::<Vec<_>>()).unwrap_or_default());
    v["manifests"] = json!(parsed.as_ref().map(|p| p.children().iter().map(descriptor_json).collect::<Vec<_>>()).unwrap_or_default());
    v["parents"] = json!(parents);
    let mut list = Vec::new();
    for r in &referrers {
        let mut d = crate::registry::referrer_descriptor(&pk, &f.p.id, r).await;
        let mut out = json!({ "media_type": d["mediaType"].take(), "digest": d["digest"].take(), "size": d["size"].take() });
        if let Some(a) = d.get_mut("artifactType") {
            out["artifact_type"] = a.take();
        }
        if let Some(a) = d.get_mut("annotations") {
            out["annotations"] = a.take();
        }
        list.push(out);
    }
    v["referrers_list"] = json!(list);
    v["pull_command"] = json!(pull_command(&pk, &f.p.kind, &f.full, Some(&m.digest)));
    Ok(Json(v))
}

async fn delete_version(State(pk): S, Path((owner, name, digest)): Path<(String, String, String)>, parts: Parts) -> R<StatusCode> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.manage(&pk, &c, Act::Delete)?;
    f.live()?;
    let d = digest_param(&digest)?;
    let n = pk.db.write(|x| store::delete_manifests(x, &f.p.id, &[d.to_string()]))?;
    if n == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such version"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn tags(State(pk): S, Path((owner, name)): Path<(String, String)>, Query(q): Query<Page>, parts: Parts) -> R<Response> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.read(&pk, &c)?;
    let limit = q.limit()?;
    let after = q.after.clone().unwrap_or_default();
    let rows: Vec<(String, String, i64, String)> = pk.db.read(|x| x.query("SELECT tag, digest, updated_at, updated_by FROM tags WHERE package_id = ? AND tag > ? ORDER BY tag LIMIT ?", params![f.p.id, after, limit + 1], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
    let more = rows.len() as i64 > limit;
    let rows: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next = more.then(|| rows.last().map(|r| r.0.clone())).flatten();
    Ok(paged(rows.into_iter().map(|(t, d, at, by)| json!({ "tag": t, "digest": d, "updated_at": at, "updated_by": identity(&by) })).collect(), next))
}

async fn untag(State(pk): S, Path((owner, name, tag)): Path<(String, String, String)>, parts: Parts) -> R<StatusCode> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    if !f.can(&pk, &c, Act::Write) {
        return Err(if f.p.deleted_at.is_none() && f.can(&pk, &c, Act::Read) { ApiError::new(StatusCode::FORBIDDEN, "untagging needs write") } else { ApiError::not_found() });
    }
    f.live()?;
    let n = pk.db.write(|x| x.execute("DELETE FROM tags WHERE package_id = ? AND tag = ?", [&f.p.id, &tag]))?;
    if n == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such tag"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn pulls(State(pk): S, Path((owner, name)): Path<(String, String)>, Query(q): Query<DaysQuery>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let f = found(&pk, &c, &owner, &name, parts.uri.path()).await?;
    f.read(&pk, &c)?;
    let days = days_param(q.days.as_deref(), 365)?;
    let now = pk.now();
    let start = now - now.rem_euclid(DAY_MS) - (days - 1) * DAY_MS;
    let rows: HashMap<String, (i64, i64)> = pk.db.read(|x| x.query("SELECT day, pulls, bytes FROM pulls_daily WHERE package_id = ? AND day >= ?", params![f.p.id, day_of(start)], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))))?.into_iter().collect();
    let out: Vec<Value> = (0..days)
        .map(|i| {
            let day = day_of(start + i * DAY_MS);
            let (p, b) = rows.get(&day).copied().unwrap_or_default();
            json!({ "day": day, "pulls": p, "bytes": b })
        })
        .collect();
    Ok(Json(json!({ "days": out })))
}

async fn for_repo(State(pk): S, Path((owner, repo)): Path<(String, String)>, parts: Parts) -> R<Json<Value>> {
    let c = who(&pk, &parts).await?;
    let o = find_owner(&pk, &owner, parts.uri.path())?;
    let perm = pk.perm(&c, &o.id).await.map_err(ApiError::unavailable)?;
    let r = pk.owners.repo(&o.id, &repo).map_err(ApiError::unavailable)?.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such repo"))?;
    if !(r.public || (perm >= Perm::Read && repo_grant_allows(&c, &r.full_name, Act::Read))) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such repo"));
    }
    let rows: Vec<PackageRow> = pk.db.read(|x| x.query(&format!("SELECT {PKG_COLS} FROM packages WHERE repo_id = ? AND owner_id = ? AND deleted_at IS NULL AND published_at IS NOT NULL ORDER BY name LIMIT 100"), [&r.id, &o.id], store::pkg_row))?;
    let mut out = Vec::new();
    for p in rows {
        if pk.may_with(&c, perm, &format!("{}/{}", o.name, p.name), Some(&p), Act::Read) {
            let s = stats(&pk, &p)?;
            out.push(summary(&pk, &o, &p, &c, perm, &s));
        }
    }
    Ok(Json(json!(out)))
}
