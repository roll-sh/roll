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
use roll_crypto::sha2::{Digest, Sha256};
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
    target TEXT,
    UNIQUE (repo_id, tag)
);
CREATE INDEX IF NOT EXISTS releases_repo ON releases (repo_id, created_ms);
-- A release's uploaded files (GitHub's release assets): the bytes are one object under
-- `object_key`, never rewritten; `downloads` counts the ones served. `created_ms` in unix
-- milliseconds. `sha256`: the bytes' hex SHA-256, taken as they streamed in (none on rows from
-- before it was kept). `state`: 'uploading' (the row comes first and holds the name and the limits while
-- the bytes come), 'ready' (shown and served), 'deleting' (its object goes, then the row): a row
-- left 'uploading' or 'deleting' an hour is swept with its object, so no object outlives its row.
CREATE TABLE IF NOT EXISTS release_assets (
    id TEXT PRIMARY KEY,
    release_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    name TEXT NOT NULL,
    size INTEGER NOT NULL,
    content_type TEXT NOT NULL,
    object_key TEXT NOT NULL,
    uploaded_by TEXT,
    downloads INTEGER NOT NULL DEFAULT 0,
    created_ms INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'ready',
    sha256 TEXT,
    UNIQUE (release_id, name)
);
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
        .route("/v1/code/repos/{owner}/{repo}/releases/latest/download/{name}", get(download_latest))
        .route("/v1/code/repos/{owner}/{repo}/releases/download/{*path}", get(download_named))
        .route("/v1/code/repos/{owner}/{repo}/releases/tags/{*tag}", get(by_tag))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}", axum::routing::patch(update).delete(remove))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets", axum::routing::post(upload_asset))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets/{asset}", get(download_asset).delete(remove_asset))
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
    /// A draft's: the changeset its tag is made at when it's published (the tag didn't exist).
    target: Option<String>,
}

const COLS: &str = "id, tag, name, body, draft, prerelease, created_by, created_ms, published_ms, target";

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
        target: r.get(9)?,
    })
}

/// No bot makes, publishes or deletes a release: it would tag and announce code no person
/// approved (bots push no tags either, `BotCaller::may_push`).
fn refuse_bot(caller: &Caller) -> Result<()> {
    match caller.bot() {
        Some(_) => Err(Error::Coded(403, "bot_release", "Bots don't release. A person publishes a release.".into())),
        None => Ok(()),
    }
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

/// What a release's view reads outside the database: its tag's revision now (none once the tag
/// is gone, or before a draft's is made) and who made it.
struct Seen {
    changeset: Option<String>,
    git: Option<String>,
    author: Option<Value>,
    /// Its uploaded files, oldest first.
    assets: Vec<Value>,
}

fn seen(code: &Code, r: &crate::model::RepoRow, x: &Row) -> Result<Seen> {
    let cs = code.store.get_ref(&r.id, &format!("refs/tags/{}", x.tag))?;
    let git = match &cs {
        Some(cs) => code.store.info(&r.id, cs)?.and_then(|i| i.git_commit).map(|g| g.hex()),
        None => None,
    };
    let author = match &x.created_by {
        Some(id) => code.db.owner_by_id(id)?.map(|o| json!({ "name": o.name, "display_name": o.display_name })),
        None => None,
    };
    let assets = code.db.sql().query(
        "SELECT id, name, size, content_type, downloads, created_ms, sha256 FROM release_assets WHERE release_id = ? AND state = 'ready' ORDER BY created_ms, id",
        params![x.id],
        |a| {
            Ok(json!({ "id": a.get::<_, String>(0)?, "name": a.get::<_, String>(1)?, "size": a.get::<_, i64>(2)?,
                "content_type": a.get::<_, String>(3)?, "downloads": a.get::<_, i64>(4)?, "created_at": a.get::<_, i64>(5)? / 1000,
                "digest": digest(a.get(6)?) }))
        },
    )?;
    Ok(Seen { changeset: cs.as_ref().map(cs_id), git, author, assets })
}

/// A release as the API answers it.
fn shape(x: &Row, s: &Seen, latest: bool) -> Value {
    json!({
        "id": x.id,
        "tag": x.tag,
        "name": if x.name.is_empty() { &x.tag } else { &x.name },
        "body": x.body,
        "draft": x.draft,
        "prerelease": x.prerelease,
        "latest": latest,
        "author": s.author,
        "changeset": s.changeset,
        "git": s.git,
        "assets": s.assets,
        "target": if x.draft { x.target.clone() } else { None },
        "created_at": x.created_ms / 1000,
        "published_at": x.published_ms.map(|m| m / 1000),
    })
}

fn view(code: &Code, r: &crate::model::RepoRow, x: &Row, latest: Option<&str>) -> Result<Value> {
    Ok(shape(x, &seen(code, r, x)?, latest == Some(x.id.as_str())))
}

/// The newest published release that isn't a prerelease (GitHub's "Latest").
const LATEST: &str = "SELECT id FROM releases WHERE repo_id = ? AND draft = 0 AND prerelease = 0 ORDER BY published_ms DESC, id DESC LIMIT 1";

fn latest_id(code: &Code, repo: &str) -> Result<Option<String>> {
    Ok(code.db.sql().query_row(LATEST, params![repo], |r| r.get(0)).optional()?)
}

/// A `release` event (docs/code/http-api.md, "Events"): what happened and the release as the
/// write left it.
fn event(action: &str, release: Value) -> Value {
    json!({ "action": action, "release": release })
}

/// Promise `action`'s event for `x` in the write `c` (its `latest` as the transaction leaves it).
/// Returns the event to emit once the write is in.
fn promise(c: &code_sql::Conn<'_>, promised: &mut crate::webhooks::Promises, repo: &str, x: &Row, s: &Seen, action: &str) -> code_sql::Result<Value> {
    let latest: Option<String> = c.query_row(LATEST, params![repo], |r| r.get(0)).optional()?;
    let ev = event(action, shape(x, s, latest.as_deref() == Some(x.id.as_str())));
    promised.promise(c, repo, "release", &x.id, Some(&ev))?;
    Ok(ev)
}

fn one(code: &Code, repo: &str, clause: &str, key: &str) -> Result<Option<Row>> {
    Ok(code.db.sql().query_row(&format!("SELECT {COLS} FROM releases WHERE repo_id = ? AND {clause} = ?"), params![repo, key], row).optional()?)
}

fn one_in(c: &code_sql::Conn<'_>, repo: &str, id: &str) -> code_sql::Result<Option<Row>> {
    c.query_row(&format!("SELECT {COLS} FROM releases WHERE repo_id = ? AND id = ?"), params![repo, id], row).optional()
}

/// Make `tag` at `cs` (it didn't exist), and say so as a git push of it would (a `push` event:
/// webhooks and automations keyed on tags hear of a release's too). The caller removes it again
/// with [`unmake_tag`] when the release it was made for isn't stored.
async fn make_tag(code: &Code, r: &crate::model::RepoRow, tag: &str, cs: code_store::ChangesetId, by: Option<&str>) -> Result<()> {
    let name = format!("refs/tags/{tag}");
    code.store.update_ref(&r.id, &name, Expect::Absent, Some(cs)).await.map_err(|e| Error::Conflict(format!("the tag {tag} couldn't be made: {e:#}")))?;
    let after = code.store.info(&r.id, &cs)?.and_then(|i| i.git_commit).map(|g| g.hex());
    code.emit(&r.id, "push", json!({ "ref": name, "before": null, "after": after, "pusher": by, "accepted": true, "reason": null }));
    Ok(())
}

/// Take back a tag this request made, if it's still where it was made (a `push` deleting it).
async fn unmake_tag(code: &Code, r: &crate::model::RepoRow, tag: &str, cs: code_store::ChangesetId, by: Option<&str>) {
    let name = format!("refs/tags/{tag}");
    if code.store.update_ref(&r.id, &name, Expect::Is(cs), None).await.is_ok() {
        let before = code.store.info(&r.id, &cs).ok().flatten().and_then(|i| i.git_commit).map(|g| g.hex());
        code.emit(&r.id, "push", json!({ "ref": name, "before": before, "after": null, "pusher": by, "accepted": true, "reason": null }));
    }
}

/// Who a release's tag is pushed by, as a git push names its pusher: the caller's owner name.
fn pusher(code: &Code, caller: &Caller) -> Option<String> {
    code.credit(caller).and_then(|c| code.db.owner_by_id(&c.owner_id).ok().flatten()).map(|o| o.name)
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

/// `POST /releases`: a release of `tag`. A published one makes the tag at `target` when it doesn't
/// exist yet; a draft only remembers where, and makes it when it's published (a draft announces
/// nothing: GitHub's).
async fn create(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let n: New = parsed(b)?;
    let tag = n.tag.trim().to_string();
    if !valid_tag(&tag) {
        return Err(Error::Invalid(format!("{tag:?} isn't a tag name")));
    }
    check_text(&n.name, &n.body)?;
    if one(&code, &r.id, "tag", &tag)?.is_some() {
        return Err(Error::Coded(409, "release_exists", format!("{tag} has a release already")));
    }
    let asked = n.target.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let (mut target, mut made) = (None, None);
    match code.store.get_ref(&r.id, &format!("refs/tags/{tag}"))? {
        // A tag that exists stays where it is: a different target is a mistake, not a move.
        Some(at) => {
            if let Some(t) = asked
                && at != code.resolve_rev(&r, t)?
            {
                return Err(Error::Coded(409, "tag_exists", format!("the tag {tag} exists and isn't at {t}")));
            }
        }
        None => {
            let cs = code.resolve_rev(&r, asked.unwrap_or(&r.default_branch))?;
            if n.draft {
                target = Some(cs_id(&cs));
            } else {
                make_tag(&code, &r, &tag, cs, pusher(&code, &caller).as_deref()).await?;
                made = Some(cs);
            }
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
        target,
    };
    let s = seen(&code, &r, &x)?;
    let action = if x.draft { "created" } else { "published" };
    let stored = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        let n = c.execute(
            &format!("INSERT INTO releases (repo_id, {COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING"),
            params![r.id, x.id, x.tag, x.name, x.body, x.draft as i64, x.prerelease as i64, x.created_by, x.created_ms, x.published_ms, x.target],
        )?;
        if n == 0 {
            return Ok::<_, Error>(None);
        }
        let ev = promise(c, &mut promised, &r.id, &x, &s, action)?;
        Ok(Some((promised, ev)))
    });
    // Another request's release of the tag won the race, or the write failed: the tag this one
    // made goes again.
    if let (false, Some(cs)) = (matches!(stored, Ok(Some(_))), made) {
        unmake_tag(&code, &r, &x.tag, cs, pusher(&code, &caller).as_deref()).await;
    }
    let (mut promised, ev) = stored?.ok_or_else(|| Error::Coded(409, "release_exists", format!("{} has a release already", x.tag)))?;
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

impl Patch {
    /// The release as this patch leaves it, from the row as read in the write.
    fn apply(&self, mut x: Row, now: i64) -> Result<Row> {
        if let Some(n) = &self.name {
            x.name = n.trim().to_string();
        }
        if let Some(b) = &self.body {
            x.body = b.clone();
        }
        check_text(&x.name, &x.body)?;
        if let Some(d) = self.draft {
            x.published_ms = match (x.draft, d) {
                (true, false) => Some(now),
                (_, true) => None,
                (false, false) => x.published_ms,
            };
            x.draft = d;
        }
        if let Some(pre) = self.prerelease {
            x.prerelease = pre;
        }
        Ok(x)
    }
}

/// `PATCH /releases/{id}`: its title, notes, draft or prerelease. Publishing a draft dates it and
/// makes its tag (where the draft said, when the tag still doesn't exist). The row is read and
/// written in one transaction: two edits never undo each other, and an edit of a release just
/// deleted is a 404.
async fn update(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let p: Patch = parsed(b)?;
    let before = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    // Publishing a draft whose tag doesn't exist: make it first, where the draft said.
    let mut made = None;
    if before.draft && p.draft == Some(false) && code.store.get_ref(&r.id, &format!("refs/tags/{}", before.tag))?.is_none() {
        let at = before.target.as_deref().unwrap_or(&r.default_branch);
        let cs = code.resolve_rev(&r, at)?;
        make_tag(&code, &r, &before.tag, cs, pusher(&code, &caller).as_deref()).await?;
        made = Some(cs);
    }
    let s = seen(&code, &r, &before)?;
    let now = code_store::now_ms();
    let written = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        let Some(was) = one_in(c, &r.id, &id)? else { return Ok::<_, Error>(None) };
        let was_draft = was.draft;
        let x = p.apply(was, now)?;
        c.execute(
            "UPDATE releases SET name = ?, body = ?, draft = ?, prerelease = ?, published_ms = ? WHERE id = ? AND repo_id = ?",
            params![x.name, x.body, x.draft as i64, x.prerelease as i64, x.published_ms, x.id, r.id],
        )?;
        let action = if was_draft && !x.draft { "published" } else { "edited" };
        let ev = promise(c, &mut promised, &r.id, &x, &s, action)?;
        Ok(Some((promised, ev)))
    });
    if let (false, Some(cs)) = (matches!(written, Ok(Some(_))), made) {
        unmake_tag(&code, &r, &before.tag, cs, pusher(&code, &caller).as_deref()).await;
    }
    let (mut promised, ev) = written?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    let shown = ev["release"].clone();
    code.emit_kept(&mut promised, &r.id, "release", ev);
    Ok(Json(shown))
}

/// `DELETE /releases/{id}`: the release goes, its tag stays.
async fn remove(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    let s = seen(&code, &r, &x)?;
    let gone = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        // As it was when it went (read in the same write), and never the latest any more.
        let Some(was) = one_in(c, &r.id, &id)? else { return Ok::<_, Error>(None) };
        c.execute("DELETE FROM releases WHERE id = ? AND repo_id = ?", params![id, r.id])?;
        // Its files go with it: marked 'deleting' here, then each object and its row once this is
        // in (a crash between leaves rows the sweep finishes, never an object nothing names).
        let keys: Vec<(String, String)> = c.query("SELECT id, object_key FROM release_assets WHERE release_id = ?", params![id], |a| Ok((a.get(0)?, a.get(1)?)))?;
        c.execute("UPDATE release_assets SET state = 'deleting', name = id, created_ms = ? WHERE release_id = ?", params![code_store::now_ms(), id])?;
        let ev = event("deleted", shape(&was, &s, false));
        promised.promise(c, &r.id, "release", &id, Some(&ev))?;
        Ok(Some((promised, ev, keys)))
    })?;
    let Some((mut promised, ev, keys)) = gone else { return Err(Error::NotFound(format!("release {id}"))) };
    for (asset, key) in keys {
        if code.objects.delete(&key).await.is_ok() {
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ?", params![asset])?));
        }
    }
    code.emit_kept(&mut promised, &r.id, "release", ev);
    Ok(StatusCode::NO_CONTENT)
}

/// The largest file a release holds (GitHub's is 2 GiB).
pub const MAX_ASSET: u64 = 2 << 30;
/// The most files one release holds.
const MAX_ASSETS: i64 = 100;
/// The most bytes of release files one repo holds, all its releases together.
pub const MAX_REPO_ASSET_BYTES: i64 = 10 << 30;

/// Where a repo's release files live in object storage: theirs alone (keys carry roll's own ids).
/// A file's `digest` as GitHub's release assets give it: `sha256:<hex>`, or null for one kept
/// before roll took it.
fn digest(sha256: Option<String>) -> Value {
    sha256.map_or(Value::Null, |h| Value::String(format!("sha256:{h}")))
}

pub(crate) fn assets_prefix(repo: &str) -> String {
    format!("code/release-assets/{repo}/")
}
const TOO_BIG: &str = "over a release asset's limit";

/// A file name a release may hold: 1–255 characters, no `/`, `\`, NUL or control character, not
/// `.` or `..` (it's a download's name too).
fn valid_asset_name(n: &str) -> bool {
    !n.is_empty() && n.chars().count() <= 255 && n != "." && n != ".." && !n.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

#[derive(Deserialize)]
struct AssetName {
    name: String,
}

/// The release `id` of the repo as `caller` reads it: a draft's only for its writers.
fn visible(code: &Code, caller: &Caller, r: &crate::model::RepoRow, id: &str) -> Result<Row> {
    one(code, &r.id, "id", id)?.filter(|x| !x.draft || code.check_write(caller, r).is_ok()).ok_or_else(|| Error::NotFound(format!("release {id}")))
}

/// `POST /releases/{id}/assets?name=`: a file for the release, its bytes the request's body,
/// streamed to object storage (never held whole); 413 past [`MAX_ASSET`], 409 for a name the
/// release has. Writers, never a bot.
async fn upload_asset(
    State(code): S,
    caller: Caller,
    parts: axum::http::request::Parts,
    Path((owner, repo, id)): Path<(String, String, String)>,
    Query(q): Query<AssetName>,
    headers: axum::http::HeaderMap,
    body: axum::body::Body,
) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    let name = q.name.trim().to_string();
    if !valid_asset_name(&name) {
        return Err(Error::Invalid(format!("{name:?} isn't a file name a release holds")));
    }
    // One of the caller's stream slots while the bytes come (the event streams' and archives' limits).
    let _slot = match code.stream_permit(crate::api::stream_key(&code, &caller, &parts)) {
        Ok(p) => p,
        Err(resp) => return Err(Error::Coded(429, "too_many_streams", resp_text(*resp).await)),
    };
    // What earlier uploads or deletions of this repo left half done goes first.
    sweep(&code, &r.id).await;
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 200)
        .unwrap_or("application/octet-stream")
        .to_string();
    // A body that says it's too big is refused before a byte is read (a browser shows this 413;
    // one cut off midway reads as a network error).
    let declared: Option<u64> = headers.get(axum::http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    if declared.is_some_and(|n| n > MAX_ASSET) {
        return Err(too_big());
    }
    let asset = new_id("ras");
    let key = format!("{}{asset}", assets_prefix(&r.id));
    let now = code_store::now_ms();
    let by = code.credit(&caller).map(|c| c.owner_id);
    // The row first, 'uploading': it holds the name and a place in the limits, and if the bytes
    // never finish (a disconnect, a crash) the sweep finds it and takes its object.
    code.db.sql().write(|c| {
        if one_in(c, &r.id, &x.id)?.is_none() {
            return Err(Error::NotFound(format!("release {id}")));
        }
        let (count, taken, held): (i64, i64, i64) = c.query_row(
            "SELECT (SELECT COUNT(*) FROM release_assets WHERE release_id = ? AND state <> 'deleting'), \
                    (SELECT COUNT(*) FROM release_assets WHERE release_id = ? AND name = ?), \
                    (SELECT COALESCE(SUM(size), 0) FROM release_assets WHERE repo_id = ? AND state <> 'deleting')",
            params![x.id, x.id, name, r.id],
            |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?)),
        )?;
        if taken > 0 {
            return Err(Error::Coded(409, "asset_exists", format!("{} has a file named {name}", x.tag)));
        }
        if count >= MAX_ASSETS {
            return Err(Error::Coded(422, "too_many_assets", format!("a release holds at most {MAX_ASSETS} files")));
        }
        if held >= MAX_REPO_ASSET_BYTES || declared.is_some_and(|n| held + n as i64 > MAX_REPO_ASSET_BYTES) {
            return Err(repo_full());
        }
        c.execute(
            "INSERT INTO release_assets (id, release_id, repo_id, name, size, content_type, object_key, uploaded_by, created_ms, state) \
             VALUES (?, ?, ?, ?, 0, ?, ?, ?, ?, 'uploading')",
            params![asset, x.id, r.id, name, content_type, key, by, now],
        )?;
        Ok(())
    })?;
    // Live on this node while its bytes come: the sweep never takes it, however long it takes.
    let _live = Live::hold(&asset);
    // Counted and hashed as it streams: past the limit the upload stops, never buffers the rest.
    let mut seen = 0u64;
    let hasher = Arc::new(std::sync::Mutex::new(<Sha256 as Digest>::new()));
    let hashing = hasher.clone();
    let counted = futures::StreamExt::map(body.into_data_stream(), move |chunk| {
        let chunk = chunk.map_err(std::io::Error::other)?;
        seen += chunk.len() as u64;
        if seen > MAX_ASSET {
            return Err(std::io::Error::other(TOO_BIG));
        }
        hashing.lock().unwrap_or_else(|e| e.into_inner()).update(&chunk);
        Ok::<_, std::io::Error>(chunk)
    });
    let uploaded = code.objects.upload(&key, tokio_util::io::StreamReader::new(counted)).await;
    let sha256 = hex::encode(std::mem::take(&mut *hasher.lock().unwrap_or_else(|e| e.into_inner())).finalize());
    let done = match uploaded {
        Ok(size) => code.db.sql().write(|c| {
            // The release (and so this row) may have gone meanwhile; the repo's bytes are counted
            // again with this file's real size.
            let held: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM release_assets WHERE repo_id = ? AND id <> ? AND state <> 'deleting'", params![r.id, asset], |a| a.get(0))?;
            if held + size as i64 > MAX_REPO_ASSET_BYTES {
                return Err(repo_full());
            }
            let n = c.execute("UPDATE release_assets SET size = ?, sha256 = ?, state = 'ready' WHERE id = ? AND state = 'uploading'", params![size as i64, sha256, asset])?;
            if n == 0 {
                return Err(Error::Coded(409, "asset_exists", format!("{} is gone", x.tag)));
            }
            Ok(size)
        }),
        Err(e) => Err(if format!("{e:#}").contains(TOO_BIG) {
            too_big()
        } else {
            Error::Internal(e)
        }),
    };
    match done {
        Ok(size) => Ok((
            StatusCode::CREATED,
            Json(json!({ "id": asset, "name": name, "size": size, "content_type": content_type, "downloads": 0, "created_at": now / 1000, "digest": digest(Some(sha256)) })),
        )),
        Err(e) => {
            // Not stored: the object, then its row (a crash in between is the sweep's).
            let _ = code.objects.delete(&key).await;
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ?", params![asset])?));
            Err(e)
        }
    }
}

/// How long a file may stay half uploaded, with no upload of it live on this node, before the
/// sweep takes it (a dropped connection, a crash, the repo moving to another node mid-upload).
const HALF_DONE_MS: i64 = 60 * 60 * 1000;

/// The uploads whose bytes are streaming in on this node: the sweep leaves their rows alone.
static LIVE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// An upload in [`LIVE`] while it's held.
struct Live(String);

impl Live {
    fn hold(asset: &str) -> Self {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert(asset.to_string());
        Live(asset.to_string())
    }

    fn is(asset: &str) -> bool {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).contains(asset)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// Take what a repo's uploads or deletions left half done: every 'deleting' row (its delete was
/// asked for; one that failed is tried again), and 'uploading' rows an hour old that aren't live
/// here. Each row's object goes, then the row. Runs at an upload, on the repo's owner; a repo's
/// deletion takes the rest.
async fn sweep(code: &Code, repo: &str) {
    let cutoff = code_store::now_ms() - HALF_DONE_MS;
    let stale: Vec<(String, String)> = code
        .db
        .sql()
        .query(
            "SELECT id, object_key FROM release_assets WHERE repo_id = ? AND (state = 'deleting' OR (state = 'uploading' AND created_ms < ?))",
            params![repo, cutoff],
            |a| Ok((a.get(0)?, a.get(1)?)),
        )
        .unwrap_or_default();
    for (id, key) in stale.into_iter().filter(|(id, _)| !Live::is(id)) {
        if code.objects.delete(&key).await.is_ok() {
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ? AND state <> 'ready'", params![id])?));
        }
    }
}

fn too_big() -> Error {
    Error::Coded(413, "asset_too_large", format!("a release's file is at most {} GiB", MAX_ASSET >> 30))
}

fn repo_full() -> Error {
    Error::Coded(413, "repo_assets_full", format!("a repo's release files are at most {} GiB together", MAX_REPO_ASSET_BYTES >> 30))
}

/// A refusal's words (a 429's JSON `error`), for a coded error of our own.
async fn resp_text(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap_or_default();
    serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| "too many streams open; try again shortly".into())
}

/// `GET /releases/{id}/assets/{asset}`: the file (see [`serve`]). Readers of the repo; a draft's
/// only its writers.
async fn download_asset(
    State(code): S,
    caller: Caller,
    Path((owner, repo, id, asset)): Path<(String, String, String, String)>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    let x = visible(&code, &caller, &r, &id)?;
    serve(&code, &x, "id", &asset, &method, &headers).await
}

/// `GET /releases/download/{tag}/{name}`: a release's file by its tag and name (GitHub's
/// `/releases/download/<tag>/<name>`), a link that stays the same; the tag may hold `/`, a name
/// never does. A draft's only for its writers.
async fn download_named(
    State(code): S,
    caller: Caller,
    Path((owner, repo, path)): Path<(String, String, String)>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    let (tag, name) = path.rsplit_once('/').ok_or_else(|| Error::NotFound(format!("release file {path}")))?;
    let x = one(&code, &r.id, "tag", tag)?
        .filter(|x| !x.draft || code.check_write(&caller, &r).is_ok())
        .ok_or_else(|| Error::NotFound(format!("release {tag}")))?;
    serve(&code, &x, "name", name, &method, &headers).await
}

/// `GET /releases/latest/download/{name}`: the file named `name` of the latest release (GitHub's
/// `/releases/latest/download/<name>`): the newest build's link that never changes.
async fn download_latest(
    State(code): S,
    caller: Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    let x = match latest_id(&code, &r.id)? {
        Some(id) => one(&code, &r.id, "id", &id)?,
        None => None,
    }
    .ok_or_else(|| Error::NotFound("a latest release".into()))?;
    serve(&code, &x, "name", &name, &method, &headers).await
}

/// The bytes of release `x`'s ready file whose `column` (`id` or `name`) is `key`, streamed from
/// object storage as a download (`Content-Disposition`). Its ETag is its SHA-256 (its id for a
/// file kept before that): a file's bytes never change. `If-None-Match` answers 304; one
/// `Range` answers 206 (416 past the end) unless `If-Range` names another file, so a download
/// that broke resumes. Each one served whole counts (never a HEAD, or a part of the file). A HEAD
/// answers the headers alone, opening nothing.
async fn serve(code: &Code, x: &Row, column: &str, key: &str, method: &axum::http::Method, headers: &axum::http::HeaderMap) -> Result<axum::response::Response> {
    use axum::http::{HeaderValue, header};
    use axum::response::IntoResponse;
    let (asset, name, content_type, object, size, sha256): (String, String, String, String, i64, Option<String>) = code
        .db
        .sql()
        .query_row(
            &format!("SELECT id, name, content_type, object_key, size, sha256 FROM release_assets WHERE release_id = ? AND {column} = ? AND state = 'ready'"),
            params![x.id, key],
            |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?, a.get(3)?, a.get(4)?, a.get(5)?)),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("release file {key}")))?;
    let size = size.max(0) as u64;
    let etag = format!("\"{}\"", sha256.as_deref().unwrap_or(&asset));
    let header_str = |n: header::HeaderName| headers.get(n).and_then(|v| v.to_str().ok());
    let tagged = |mut res: axum::response::Response| {
        let h = res.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        res
    };
    let names_this = |t: &str| {
        let t = t.trim().trim_start_matches("W/");
        t == etag || t == "*"
    };
    if header_str(header::IF_NONE_MATCH).is_some_and(|v| v.split(',').any(names_this)) {
        return Ok(tagged(StatusCode::NOT_MODIFIED.into_response()));
    }
    let range = match header_str(header::IF_RANGE) {
        Some(v) if v.trim() != etag => None,
        _ => byte_range(header_str(header::RANGE), size),
    };
    let range = match range {
        Some(Err(())) => {
            let mut res = tagged(StatusCode::RANGE_NOT_SATISFIABLE.into_response());
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                res.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return Ok(res);
        }
        Some(Ok(r)) => Some(r),
        None => None,
    };
    let body = if method == axum::http::Method::HEAD {
        axum::body::Body::empty()
    } else {
        let (stream, _) = code.objects.get_stream(&object, range.clone()).await.map_err(Error::Internal)?.ok_or_else(|| Error::NotFound(format!("release file {key}")))?;
        if range.as_ref().is_none_or(|r| r.start == 0 && r.end == size) {
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("UPDATE release_assets SET downloads = downloads + 1 WHERE id = ?", params![asset])?));
        }
        axum::body::Body::from_stream(futures::StreamExt::map(stream, |b| b.map_err(std::io::Error::other)))
    };
    let mut res = tagged(body.into_response());
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    match &range {
        Some(r) => {
            *res.status_mut() = StatusCode::PARTIAL_CONTENT;
            let h = res.headers_mut();
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(r.end - r.start));
            if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{size}", r.start, r.end - 1)) {
                h.insert(header::CONTENT_RANGE, v);
            }
        }
        None => {
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
        }
    }
    let h = res.headers_mut();
    // The name as given, quotes and odd characters dashed in the header's plain form.
    let plain: String = name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '-' }).collect();
    // The name itself too, percent-encoded (RFC 6266's `filename*`): a browser shows `发布说明.pdf`.
    let utf8: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{utf8}")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

/// One `Range: bytes=` range of a file `size` bytes long (RFC 9110 §14.1.2): `Some(Ok(range))`
/// to serve that part, `Some(Err(()))` for one that starts past the end (416), `None` to serve
/// it whole (no range, several of them, or one that doesn't parse).
fn byte_range(h: Option<&str>, size: u64) -> Option<std::result::Result<std::ops::Range<u64>, ()>> {
    let spec = h?.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (first, last) = spec.split_once('-')?;
    let (first, last) = (first.trim(), last.trim());
    let range = if first.is_empty() {
        // The last `n` bytes.
        let n: u64 = last.parse().ok()?;
        size.saturating_sub(n)..size
    } else {
        let start: u64 = first.parse().ok()?;
        let end = if last.is_empty() { u64::MAX } else { last.parse::<u64>().ok()?.saturating_add(1) };
        // A last byte before the first isn't a range at all: the whole file.
        if end <= start {
            return None;
        }
        start..end.min(size)
    };
    if range.start >= range.end {
        return Some(Err(()));
    }
    Some(Ok(range))
}

/// `DELETE /releases/{id}/assets/{asset}`: the file goes (its object once its row is gone).
async fn remove_asset(State(code): S, caller: Caller, Path((owner, repo, id, asset)): Path<(String, String, String, String)>) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    // Marked 'deleting' (gone from view at once), then its object, then its row: a crash or a failed
    // delete between leaves a row the repo's next upload finishes, never an object nothing names.
    let key: Option<String> = code.db.sql().write(|c| {
        let key: Option<String> = c
            .query_row("SELECT object_key FROM release_assets WHERE id = ? AND release_id = ? AND repo_id = ? AND state = 'ready'", params![asset, id, r.id], |a| a.get(0))
            .optional()?;
        if key.is_some() {
            // Its name (and its place in the limits) is free at once: the row keeps only its object.
            c.execute("UPDATE release_assets SET state = 'deleting', name = id, created_ms = ? WHERE id = ?", params![code_store::now_ms(), asset])?;
        }
        Ok::<_, Error>(key)
    })?;
    let key = key.ok_or_else(|| Error::NotFound(format!("asset {asset}")))?;
    if code.objects.delete(&key).await.is_ok() {
        code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ?", params![asset])?))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::{byte_range, valid_tag};

    #[test]
    fn byte_ranges_follow_rfc_9110() {
        let r = |h: &str| byte_range(Some(h), 10);
        assert_eq!(r("bytes=0-3"), Some(Ok(0..4)));
        assert_eq!(r("bytes=4-"), Some(Ok(4..10)));
        assert_eq!(r("bytes=-3"), Some(Ok(7..10)));
        assert_eq!(r("bytes=-30"), Some(Ok(0..10)));
        assert_eq!(r("bytes=8-99"), Some(Ok(8..10)));
        // Past the end: 416.
        assert_eq!(r("bytes=10-"), Some(Err(())));
        assert_eq!(r("bytes=12-20"), Some(Err(())));
        assert_eq!(r("bytes=-0"), Some(Err(())));
        assert_eq!(byte_range(Some("bytes=0-"), 0), Some(Err(())));
        // Not one range we read: the whole file.
        for h in ["bytes=5-3", "bytes=0-1,4-5", "items=0-1", "bytes=x-", "bytes=-"] {
            assert_eq!(r(h), None, "{h}");
        }
        assert_eq!(byte_range(None, 10), None);
    }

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
