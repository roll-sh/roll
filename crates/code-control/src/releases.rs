//! Releases (docs/code/http-api.md, "Releases"; GitHub's): a tag with a title and notes, and the
//! source archives at that tag. Anyone who reads the repo reads its published releases; its
//! writers also read drafts, and make, change and delete releases. Deleting a release keeps its
//! tag. Every route names the repo, so on a fleet it runs on the repo's owner (`cluster::classify`).

use crate::api::Body;
use crate::{Caller, Code, Error, Result, cs_id, new_id};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use code_store::Expect;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A release: a tag of the repo (`tag`, its short name) with a title and notes. `created_ms` and
-- `published_ms` in unix milliseconds (a list's order, a second apart or not); a draft has no
-- `published_ms`. `created_by` is the owner who made it (a person's or an agent's owner).
CREATE TABLE IF NOT EXISTS releases (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    name TEXT NOT NULL,
    body TEXT NOT NULL,
    draft INTEGER NOT NULL,
    prerelease INTEGER NOT NULL,
    created_by TEXT,
    created_ms INTEGER NOT NULL,
    published_ms INTEGER,
    UNIQUE (repo_id, tag)
);
CREATE INDEX IF NOT EXISTS releases_repo ON releases (repo_id, created_ms);
"#;

/// Most releases an answer holds.
const MAX_LIMIT: usize = 100;
/// A release's notes, at most (GitHub's 125,000 characters).
const MAX_BODY: usize = 125_000;
/// A title, at most.
const MAX_NAME: usize = 200;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/repos/{owner}/{repo}/releases", get(list).post(create))
        .route("/v1/code/repos/{owner}/{repo}/releases/latest", get(latest))
        .route("/v1/code/repos/{owner}/{repo}/releases/tags/{*tag}", get(by_tag))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}", axum::routing::patch(update).delete(remove))
}

struct Row {
    id: String,
    tag: String,
    name: String,
    body: String,
    draft: bool,
    prerelease: bool,
    created_by: Option<String>,
    created_ms: i64,
    published_ms: Option<i64>,
}

const COLS: &str = "id, tag, name, body, draft, prerelease, created_by, created_ms, published_ms";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        tag: r.get(1)?,
        name: r.get(2)?,
        body: r.get(3)?,
        draft: r.get::<_, i64>(4)? != 0,
        prerelease: r.get::<_, i64>(5)? != 0,
        created_by: r.get(6)?,
        created_ms: r.get(7)?,
        published_ms: r.get(8)?,
    })
}

/// A tag name a release may make: git's rules for a ref's name (`git check-ref-format`), kept short.
fn valid_tag(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 200
        && !t.starts_with(['-', '/', '.'])
        && !t.ends_with(['/', '.'])
        && !t.ends_with(".lock")
        && !t.contains("..")
        && !t.contains("//")
        && !t.contains("@{")
        && t != "@"
        && t.split('/').all(|p| !p.starts_with('.') && !p.ends_with(".lock"))
        && !t.chars().any(|c| c.is_control() || c == ' ' || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
}

/// A release as the API answers it, with its tag's revision now (null once the tag is gone).
fn view(code: &Code, r: &crate::model::RepoRow, x: &Row, latest: Option<&str>) -> Result<Value> {
    let cs = code.store.get_ref(&r.id, &format!("refs/tags/{}", x.tag))?;
    let git = match &cs {
        Some(cs) => code.store.info(&r.id, cs)?.and_then(|i| i.git_commit).map(|g| g.hex()),
        None => None,
    };
    let author = match &x.created_by {
        Some(id) => code.db.owner_by_id(id)?.map(|o| json!({ "name": o.name, "display_name": o.display_name })),
        None => None,
    };
    Ok(json!({
        "id": x.id,
        "tag": x.tag,
        "name": if x.name.is_empty() { &x.tag } else { &x.name },
        "body": x.body,
        "draft": x.draft,
        "prerelease": x.prerelease,
        "latest": latest == Some(x.id.as_str()),
        "author": author,
        "changeset": cs.as_ref().map(cs_id),
        "git": git,
        "created_at": x.created_ms / 1000,
        "published_at": x.published_ms.map(|m| m / 1000),
    }))
}

/// The newest published release that isn't a prerelease (GitHub's "Latest").
const LATEST: &str = "SELECT id FROM releases WHERE repo_id = ? AND draft = 0 AND prerelease = 0 ORDER BY published_ms DESC, id DESC LIMIT 1";

fn latest_id(code: &Code, repo: &str) -> Result<Option<String>> {
    Ok(code.db.sql().query_row(LATEST, params![repo], |r| r.get(0)).optional()?)
}

/// A `release` event (docs/code/http-api.md, "Events"): what happened and the release as it is
/// now. `view` is read before the write (it reads the store); its `latest` is decided in the
/// write's transaction, where the event is promised to webhooks (`webhooks::Promises`).
fn event(action: &str, view: &Value) -> Value {
    json!({ "action": action, "release": view })
}

/// Promise `action`'s event for the release `id` in the write `c`, with `view`'s `latest` as the
/// transaction leaves it. Returns the event to emit once the write is in.
fn promise(c: &code_sql::Conn<'_>, promised: &mut crate::webhooks::Promises, repo: &str, id: &str, action: &str, view: &Value) -> code_sql::Result<Value> {
    let latest: Option<String> = c.query_row(LATEST, params![repo], |r| r.get(0)).optional()?;
    let mut v = view.clone();
    v["latest"] = json!(latest.as_deref() == Some(id));
    let ev = event(action, &v);
    promised.promise(c, repo, "release", id, Some(&ev))?;
    Ok(ev)
}

fn one(code: &Code, repo: &str, clause: &str, key: &str) -> Result<Option<Row>> {
    Ok(code.db.sql().query_row(&format!("SELECT {COLS} FROM releases WHERE repo_id = ? AND {clause} = ?"), params![repo, key], row).optional()?)
}

#[derive(Deserialize)]
struct Page {
    before: Option<String>,
    limit: Option<usize>,
}

/// `GET /releases`: newest first; drafts only for writers. `before` is the last release seen.
async fn list(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Query(p): Query<Page>) -> Result<Json<Vec<Value>>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let writer = code.check_write(&caller, &r).is_ok();
    let limit = p.limit.unwrap_or(30).clamp(1, MAX_LIMIT);
    let after = match &p.before {
        Some(id) => Some(one(&code, &r.id, "id", id)?.ok_or_else(|| Error::Invalid(format!("before: no release {id}")))?),
        None => None,
    };
    let (ms, id) = after.map_or((i64::MAX, String::new()), |a| (a.created_ms, a.id));
    let rows: Vec<Row> = code.db.sql().query(
        &format!(
            "SELECT {COLS} FROM releases WHERE repo_id = ? AND (draft = 0 OR ? = 1) AND (created_ms < ? OR (created_ms = ? AND id < ?) OR ? = '') \
             ORDER BY created_ms DESC, id DESC LIMIT ?"
        ),
        params![r.id, writer as i64, ms, ms, id, id, limit as i64],
        row,
    )?;
    let latest = latest_id(&code, &r.id)?;
    rows.iter().map(|x| view(&code, &r, x, latest.as_deref())).collect::<Result<_>>().map(Json)
}

/// `GET /releases/latest`: 404 when there's none.
async fn latest(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let id = latest_id(&code, &r.id)?.ok_or_else(|| Error::NotFound("a latest release".into()))?;
    let x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    Ok(Json(view(&code, &r, &x, Some(&id))?))
}

/// `GET /releases/tags/{tag}`: a draft only for writers.
async fn by_tag(State(code): S, caller: Caller, Path((owner, repo, tag)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let x = one(&code, &r.id, "tag", &tag)?.filter(|x| !x.draft || code.check_write(&caller, &r).is_ok()).ok_or_else(|| Error::NotFound(format!("release {tag}")))?;
    Ok(Json(view(&code, &r, &x, latest_id(&code, &r.id)?.as_deref())?))
}

#[derive(Deserialize)]
struct New {
    tag: String,
    /// Where a tag that doesn't exist yet is made (a branch, a tag or a changeset); the default branch.
    target: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// A body read once the caller may write (a denial before a malformed body).
fn parsed<T: serde::de::DeserializeOwned>(b: Value) -> Result<T> {
    serde_json::from_value(b).map_err(|e| Error::Invalid(e.to_string()))
}

fn check_text(name: &str, body: &str) -> Result<()> {
    if name.chars().count() > MAX_NAME {
        return Err(Error::Invalid(format!("a release's title is at most {MAX_NAME} characters")));
    }
    if body.chars().count() > MAX_BODY {
        return Err(Error::Invalid(format!("a release's notes are at most {MAX_BODY} characters")));
    }
    Ok(())
}

/// `POST /releases`: a release of `tag`, made at `target` when the tag doesn't exist yet.
async fn create(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    let n: New = parsed(b)?;
    let tag = n.tag.trim().to_string();
    if !valid_tag(&tag) {
        return Err(Error::Invalid(format!("{tag:?} isn't a tag name")));
    }
    check_text(&n.name, &n.body)?;
    if one(&code, &r.id, "tag", &tag)?.is_some() {
        return Err(Error::Coded(409, "release_exists", format!("{tag} has a release already")));
    }
    let full = format!("refs/tags/{tag}");
    if code.store.get_ref(&r.id, &full)?.is_none() {
        let target = n.target.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(&r.default_branch);
        let cs = code.resolve_rev(&r, target)?;
        code.store.update_ref(&r.id, &full, Expect::Absent, Some(cs)).await.map_err(|e| Error::Conflict(format!("the tag {tag} couldn't be made: {e:#}")))?;
    } else if let Some(t) = n.target.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        // A tag that exists stays where it is: a different target is a mistake, not a move.
        let at = code.store.get_ref(&r.id, &full)?;
        if at != Some(code.resolve_rev(&r, t)?) {
            return Err(Error::Coded(409, "tag_exists", format!("the tag {tag} exists and isn't at {t}")));
        }
    }
    let now = code_store::now_ms();
    let x = Row {
        id: new_id("rel"),
        tag,
        name: n.name.trim().to_string(),
        body: n.body,
        draft: n.draft,
        prerelease: n.prerelease,
        created_by: code.credit(&caller).map(|c| c.owner_id),
        created_ms: now,
        published_ms: (!n.draft).then_some(now),
    };
    let before = view(&code, &r, &x, None)?;
    let action = if x.draft { "created" } else { "published" };
    let made = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        let n = c.execute(
            &format!("INSERT INTO releases (repo_id, {COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING"),
            params![r.id, x.id, x.tag, x.name, x.body, x.draft as i64, x.prerelease as i64, x.created_by, x.created_ms, x.published_ms],
        )?;
        if n == 0 {
            return Ok::<_, Error>(None);
        }
        let ev = promise(c, &mut promised, &r.id, &x.id, action, &before)?;
        Ok(Some((promised, ev)))
    })?;
    let Some((mut promised, ev)) = made else { return Err(Error::Coded(409, "release_exists", format!("{} has a release already", x.tag))) };
    let shown = ev["release"].clone();
    code.emit_kept(&mut promised, &r.id, "release", ev);
    Ok((StatusCode::CREATED, Json(shown)))
}

#[derive(Deserialize)]
struct Patch {
    name: Option<String>,
    body: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
}

/// `PATCH /releases/{id}`: its title, notes, draft or prerelease. Publishing a draft dates it.
async fn update(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    let p: Patch = parsed(b)?;
    let mut x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    let was_draft = x.draft;
    if let Some(n) = p.name {
        x.name = n.trim().to_string();
    }
    if let Some(b) = p.body {
        x.body = b;
    }
    check_text(&x.name, &x.body)?;
    if let Some(d) = p.draft {
        if x.draft && !d {
            x.published_ms = Some(code_store::now_ms());
        }
        if d {
            x.published_ms = None;
        }
        x.draft = d;
    }
    if let Some(pre) = p.prerelease {
        x.prerelease = pre;
    }
    let before = view(&code, &r, &x, None)?;
    let action = if was_draft && !x.draft { "published" } else { "edited" };
    let (mut promised, ev) = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        c.execute(
            "UPDATE releases SET name = ?, body = ?, draft = ?, prerelease = ?, published_ms = ? WHERE id = ? AND repo_id = ?",
            params![x.name, x.body, x.draft as i64, x.prerelease as i64, x.published_ms, x.id, r.id],
        )?;
        let ev = promise(c, &mut promised, &r.id, &x.id, action, &before)?;
        Ok::<_, Error>((promised, ev))
    })?;
    let shown = ev["release"].clone();
    code.emit_kept(&mut promised, &r.id, "release", ev);
    Ok(Json(shown))
}

/// `DELETE /releases/{id}`: the release goes, its tag stays.
async fn remove(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    let x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    let before = view(&code, &r, &x, None)?;
    let gone = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        if c.execute("DELETE FROM releases WHERE id = ? AND repo_id = ?", params![id, r.id])? == 0 {
            return Ok::<_, Error>(None);
        }
        // Gone: never the latest any more.
        let ev = event("deleted", &before);
        promised.promise(c, &r.id, "release", &id, Some(&ev))?;
        Ok(Some((promised, ev)))
    })?;
    let Some((mut promised, ev)) = gone else { return Err(Error::NotFound(format!("release {id}"))) };
    code.emit_kept(&mut promised, &r.id, "release", ev);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::valid_tag;

    #[test]
    fn tag_names_follow_gits_rules() {
        for ok in ["v1.0.0", "release/2026-12", "v2.0.0-rc.1", "1.0"] {
            assert!(valid_tag(ok), "{ok}");
        }
        for bad in ["", "-v1", "/v1", "v1/", "v1.", "a..b", "a//b", "v1.lock", "a/.b", "v 1", "v1~1", "v1^", "a:b", "a?", "a*", "a[b", "a\\b", "a@{1}", "@"] {
            assert!(!valid_tag(bad), "{bad}");
        }
    }
}
