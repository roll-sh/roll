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
-- The people watching a repo's releases (GitHub's Watch → Releases): each one published reaches
-- their inbox. `at` in unix milliseconds.
CREATE TABLE IF NOT EXISTS release_watches (
    owner_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, owner_id)
);
-- A release's uploaded files (GitHub's release assets): the bytes are one object under
-- `object_key`, never rewritten; `downloads` counts the ones served. `created_ms` in unix
-- milliseconds. `upload_key`: the key a client sent with a whole file, so the same request sent
-- again (its answer lost) gets the file back, not a 409. `replaces`/`takes_name`: a file going up in place of another of the release's
-- (named by its own id meanwhile): once ready it takes `takes_name` and the other goes, in one
-- write. `part_size`: set when the bytes came in parts, each its own object
-- (`<object_key>.p<n>`, `part_size` each, the last what's left); none for one object. `sha256`: the bytes' hex SHA-256, taken as they streamed in (none on rows from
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
    part_size INTEGER,
    replaces TEXT,
    takes_name TEXT,
    upload_key TEXT,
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
        .route("/v1/code/repos/{owner}/{repo}/releases/notes", axum::routing::post(generate_notes))
        .route("/v1/code/repos/{owner}/{repo}/releases/watch", get(watching).put(watch).delete(unwatch))
        .route("/v1/code/repos/{owner}/{repo}/releases/latest/download/{name}", get(download_latest))
        .route("/v1/code/repos/{owner}/{repo}/releases/download/{*path}", get(download_named))
        .route("/v1/code/repos/{owner}/{repo}/releases/tags/{*tag}", get(by_tag))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}", axum::routing::patch(update).delete(remove))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets", axum::routing::post(upload_asset))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets/uploads", axum::routing::post(begin_upload))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets/{asset}/parts/{n}", axum::routing::put(put_part))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets/{asset}/complete", axum::routing::post(complete_upload))
        .route("/v1/code/repos/{owner}/{repo}/releases/{id}/assets/{asset}", get(download_asset).patch(rename_asset).delete(remove_asset))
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

fn view(code: &Code, r: &crate::model::RepoRow, x: &Row, latest: Option<&str>, tagged: &Tagged) -> Result<Value> {
    let s = seen(code, r, x)?;
    let mut v = shape(x, &s, latest == Some(x.id.as_str()));
    v["previous"] = json!(if x.draft { None } else { previous(code, &r.id, &x.tag, tagged)? });
    Ok(v)
}

/// Published releases' tags by the changeset each names, newest published first (as release notes
/// read them): read once per request, for every release's `previous`.
struct Tagged(std::collections::HashMap<code_store::ChangesetId, Vec<String>>, u64, std::collections::HashMap<String, usize>);

fn tagged(code: &Code, repo_id: &str) -> Result<Tagged> {
    let tags: Vec<String> = code.db.sql().query("SELECT tag FROM releases WHERE repo_id = ? AND draft = 0 ORDER BY published_ms DESC, id DESC", params![repo_id], |a| a.get(0))?;
    // Every tag's changeset in one read of the refs, not one lookup a release.
    let at_ref: std::collections::HashMap<String, code_store::ChangesetId> = code.store.tag_changesets(repo_id)?.into_iter().collect();
    let mut at: std::collections::HashMap<code_store::ChangesetId, Vec<String>> = std::collections::HashMap::new();
    // What every answer depends on (which releases are published, in what order, at which
    // changesets): a `previous` remembered under it is never stale.
    let mut print = std::hash::DefaultHasher::new();
    // Each tag's place, newest published first: a release follows only one published before it.
    let rank: std::collections::HashMap<String, usize> = tags.iter().enumerate().map(|(i, t)| (t.clone(), i)).collect();
    for t in tags {
        if let Some(cs) = at_ref.get(&t) {
            std::hash::Hash::hash(&(&t, cs), &mut print);
            at.entry(*cs).or_default().push(t);
        }
    }
    Ok(Tagged(at, std::hash::Hasher::finish(&print), rank))
}

/// The release before `tag`'s, as its notes take it: the nearest published release in its tag's
/// first-parent history (so a hotfix branch's release isn't followed by the main line's), within
/// [`PREVIOUS_SCAN`] changesets; on its own changeset only one published before it (two releases
/// of one changeset aren't each other's); null without one.
fn previous(code: &Code, repo_id: &str, tag: &str, tagged: &Tagged) -> Result<Option<String>> {
    let Some(cur) = code.store.get_ref(repo_id, &format!("refs/tags/{tag}"))? else { return Ok(None) };
    let key = (repo_id.to_string(), tag.to_string(), cur, tagged.1);
    if let Some(p) = code.release_previous.get(&key) {
        return Ok(p);
    }
    let found = walk_back(code, repo_id, tag, cur, tagged)?;
    code.release_previous.put(key, found.clone());
    Ok(found)
}

fn walk_back(code: &Code, repo_id: &str, tag: &str, mut cur: code_store::ChangesetId, tagged: &Tagged) -> Result<Option<String>> {
    if let Some(ts) = tagged.0.get(&cur)
        && let Some(me) = ts.iter().position(|t| t == tag)
        && let Some(t) = ts.get(me + 1)
    {
        return Ok(Some(t.clone()));
    }
    for _ in 0..PREVIOUS_SCAN {
        cur = match code.store.meta(repo_id, &cur)?.and_then(|m| m.cs.parents.first().copied()) {
            Some(p) => p,
            None => break,
        };
        let mine = tagged.2.get(tag).copied().unwrap_or(0);
        if let Some(t) = tagged.0.get(&cur).and_then(|ts| ts.iter().find(|t| tagged.2.get(*t).is_some_and(|r| *r > mine))) {
            return Ok(Some(t.clone()));
        }
    }
    Ok(None)
}

/// How far back a release's `previous` is looked for (its tag's first-parent history).
const PREVIOUS_SCAN: usize = 1000;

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
    let tagged = tagged(&code, &r.id)?;
    rows.iter().map(|x| view(&code, &r, x, latest.as_deref(), &tagged)).collect::<Result<_>>().map(Json)
}

/// `GET /releases/latest`: 404 when there's none.
async fn latest(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let id = latest_id(&code, &r.id)?.ok_or_else(|| Error::NotFound("a latest release".into()))?;
    let x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    Ok(Json(view(&code, &r, &x, Some(&id), &tagged(&code, &r.id)?)?))
}

/// `GET /releases/tags/{tag}`: a draft only for writers.
async fn by_tag(State(code): S, caller: Caller, Path((owner, repo, tag)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let x = one(&code, &r.id, "tag", &tag)?.filter(|x| !x.draft || code.check_write(&caller, &r).is_ok()).ok_or_else(|| Error::NotFound(format!("release {tag}")))?;
    Ok(Json(view(&code, &r, &x, latest_id(&code, &r.id)?.as_deref(), &tagged(&code, &r.id)?)?))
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
    let told = if x.draft { Vec::new() } else { watchers(&code, &r, x.created_by.as_deref())? };
    let stored = code.db.sql().write(|c| {
        let mut promised = crate::webhooks::Promises::default();
        let n = c.execute(
            &format!("INSERT INTO releases (repo_id, {COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING"),
            params![r.id, x.id, x.tag, x.name, x.body, x.draft as i64, x.prerelease as i64, x.created_by, x.created_ms, x.published_ms, x.target],
        )?;
        if n == 0 {
            return Ok::<_, Error>(None);
        }
        tell_watchers(c, &told, &r.id, &x.id, x.created_by.as_deref())?;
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
    let by = code.credit(&caller).map(|c| c.owner_id);
    let told = if before.draft && p.draft == Some(false) { watchers(&code, &r, by.as_deref())? } else { Vec::new() };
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
        if action == "published" {
            tell_watchers(c, &told, &r.id, &x.id, by.as_deref())?;
        }
        // A draft again: its watchers' rows go (readers can't open it).
        if !was_draft && x.draft {
            c.execute("DELETE FROM inbox WHERE subject_kind = 'release' AND subject_id = ?", params![x.id])?;
        }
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
        // Nothing left to open: its watchers' rows go with it (the count matches the list).
        c.execute("DELETE FROM inbox WHERE subject_kind = 'release' AND subject_id = ?", params![id])?;
        // Its files go with it: marked 'deleting' here, then each object and its row once this is
        // in (a crash between leaves rows the sweep finishes, never an object nothing names).
        let keys: Vec<(String, String, i64, Option<i64>)> =
            c.query("SELECT id, object_key, size, part_size FROM release_assets WHERE release_id = ?", params![id], |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?, a.get(3)?)))?;
        c.execute("UPDATE release_assets SET state = 'deleting', name = id, created_ms = ? WHERE release_id = ?", params![code_store::now_ms(), id])?;
        let ev = event("deleted", shape(&was, &s, false));
        promised.promise(c, &r.id, "release", &id, Some(&ev))?;
        Ok(Some((promised, ev, keys)))
    })?;
    let Some((mut promised, ev, keys)) = gone else { return Err(Error::NotFound(format!("release {id}"))) };
    for (asset, key, size, part_size) in keys {
        if delete_bytes(&code, &key, size, part_size).await.is_ok() {
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ?", params![asset])?));
        }
    }
    code.emit_kept(&mut promised, &r.id, "release", ev);
    Ok(StatusCode::NO_CONTENT)
}

/// Most changesets generated notes look back through.
const NOTES_SCAN: usize = 1000;
/// Most changesets landed without a pull request the notes list by name.
const NOTES_DIRECT: usize = 50;

#[derive(Deserialize)]
struct NotesFor {
    tag: String,
    /// Where a tag that doesn't exist yet would be made (the default branch).
    target: Option<String>,
    /// The release to compare with (the latest published one, other than `tag`'s).
    previous: Option<String>,
}

/// `POST /releases/notes {tag, target?, previous?}` → `{name, body}`: notes for a release, as
/// GitHub generates them: the pull requests landed since the previous release (first-parent
/// history from the tag, or from where it would be made, back to the previous release's tag),
/// newest first, who landed each, the people whose first one this is, and the changesets that
/// landed without one. Writers (it's for making a release); nothing is stored.
async fn generate_notes(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<axum::response::Response> {
    let r = code.writable(&caller, &owner, &repo)?;
    let q: NotesFor = parsed(b)?;
    let tag = q.tag.trim().to_string();
    if !valid_tag(&tag) {
        return Err(Error::Invalid(format!("{tag:?} isn't a tag name git takes")));
    }
    let end = match code.store.get_ref(&r.id, &format!("refs/tags/{tag}"))? {
        Some(cs) => cs,
        None => code.resolve_rev(&r, q.target.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(&r.default_branch))?,
    };
    let log = code.store.log(&r.id, &end, &code_store::LogQuery { limit: NOTES_SCAN, ..Default::default() })?;
    // Where the range starts: the tag asked for, which must be in this one's history (a hotfix
    // branch's release isn't), or the nearest published release that is.
    let (previous, start) = match q.previous.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()) {
        Some(p) => {
            let cs = code.store.get_ref(&r.id, &format!("refs/tags/{p}"))?.ok_or_else(|| Error::NotFound(format!("tag {p}")))?;
            if !log.iter().any(|i| i.id == cs) {
                return Err(Error::Coded(422, "not_an_ancestor", format!("{p} isn't in {tag}'s history (its newest {NOTES_SCAN} changesets)")));
            }
            (Some(p), Some(cs))
        }
        None => {
            let tags: Vec<String> =
                code.db.sql().query("SELECT tag FROM releases WHERE repo_id = ? AND draft = 0 AND tag <> ? ORDER BY published_ms DESC, id DESC LIMIT 200", params![r.id, tag], |a| a.get(0))?;
            let mut at: std::collections::HashMap<code_store::ChangesetId, String> = std::collections::HashMap::new();
            for t in tags {
                if let Some(cs) = code.store.get_ref(&r.id, &format!("refs/tags/{t}"))? {
                    at.entry(cs).or_insert(t);
                }
            }
            match log.iter().find_map(|i| at.get(&i.id).map(|t| (t.clone(), i.id))) {
                Some((t, cs)) => (Some(t), Some(cs)),
                None => (None, None),
            }
        }
    };
    let whole = log.len();
    let range: Vec<code_store::ChangesetInfo> = log.into_iter().take_while(|i| Some(i.id) != start).collect();
    // Every pull request that landed as one of these changesets, by its landing.
    let ids: Vec<String> = range.iter().map(|i| cs_id(&i.id)).collect();
    let mut landed: std::collections::HashMap<String, (i64, String, String, Option<String>)> = std::collections::HashMap::new();
    // A fork's pull request's title is its author's words: the notes then say so (lockdown).
    let mut outside = false;
    for chunk in ids.chunks(100) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Text(r.id.clone())];
        args.extend(chunk.iter().map(|c| code_sql::Value::Text(c.clone())));
        #[allow(clippy::type_complexity)]
        let rows: Vec<(String, i64, String, String, Option<String>, bool)> = code.db.sql().query(
            &format!("SELECT landed_as, number, title, author, opened_by, trusted FROM changes WHERE repo_id = ? AND state = 'landed' AND landed_as IN ({marks})"),
            args,
            |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?, a.get(3)?, a.get(4)?, a.get(5)?)),
        )?;
        for (cs, n, title, author, by, trusted) in rows {
            outside |= !trusted;
            landed.insert(cs, (n, title, author, by));
        }
    }
    // Who each one is: a person's name, else the author it was opened with.
    let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut who = |author: &str, by: &Option<String>| -> String {
        match by {
            Some(id) => names.entry(id.clone()).or_insert_with(|| code.db.owner_by_id(id).ok().flatten().map(|o| o.name).unwrap_or_else(|| author.to_string())).clone(),
            None => author.to_string(),
        }
    };
    let mut body = String::from("## What's changed\n\n");
    let mut direct = Vec::new();
    let mut firsts: Vec<(String, i64)> = Vec::new();
    let mut any = false;
    for info in &range {
        match landed.get(&cs_id(&info.id)) {
            Some((n, title, author, by)) => {
                any = true;
                let name = who(author, by);
                body.push_str(&format!("- {} by @{name} in #{n}\n", title.trim()));
                // Their first pull request to land here.
                let first: Option<i64> = match by {
                    Some(id) => code.db.sql().query_row("SELECT MIN(number) FROM changes WHERE repo_id = ? AND state = 'landed' AND opened_by = ?", params![r.id, id], |a| a.get(0))?,
                    None => None,
                };
                if first == Some(*n) && !firsts.iter().any(|(w, _)| *w == name) {
                    firsts.push((name, *n));
                }
            }
            None => direct.push(info),
        }
    }
    if !any {
        body.push_str("No pull requests landed in this range.\n");
    }
    if !direct.is_empty() {
        body.push_str("\n## Landed without a pull request\n\n");
        for info in direct.iter().take(NOTES_DIRECT) {
            body.push_str(&format!("- {} ({})\n", info.summary.trim(), info.short));
        }
        if direct.len() > NOTES_DIRECT {
            body.push_str(&format!("- and {} more\n", direct.len() - NOTES_DIRECT));
        }
    }
    if !firsts.is_empty() {
        body.push_str("\n## New contributors\n\n");
        for (name, n) in firsts.iter().rev() {
            body.push_str(&format!("- @{name} made their first contribution in #{n}\n"));
        }
    }
    // Never cut short without saying so: no release in this history, and more of it than was read.
    if start.is_none() && whole == NOTES_SCAN {
        body.push_str(&format!("\n_Only the newest {NOTES_SCAN} changesets: no earlier release is in this history._\n"));
    }
    if let Some(p) = &previous {
        body.push_str(&format!("\n**Full changelog**: {p}...{tag}\n"));
    }
    let mut res = axum::response::IntoResponse::into_response(Json(json!({ "name": tag, "body": body })));
    if outside {
        res.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(res)
}

/// Most watchers one published release tells (the newest to watch first).
const WATCH_FANOUT: i64 = 1000;
/// Most pages of watchers looked through for [`WATCH_FANOUT`] who read the repo.
const WATCH_PAGES: i64 = 10;

/// Who a release published now tells: the people watching the repo's releases who read it now,
/// never `by` (who published it). Read before the publishing write.
fn watchers(code: &Code, r: &crate::model::RepoRow, by: Option<&str>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    // Page by page until enough of them read it (one who no longer does takes no one's place).
    for page in 0..WATCH_PAGES {
        let ids: Vec<String> =
            code.db.sql().query("SELECT owner_id FROM release_watches WHERE repo_id = ? ORDER BY at DESC, owner_id LIMIT ? OFFSET ?", params![r.id, WATCH_FANOUT, page * WATCH_FANOUT], |a| a.get(0))?;
        let last = (ids.len() as i64) < WATCH_FANOUT;
        for id in ids {
            if (out.len() as i64) < WATCH_FANOUT && Some(id.as_str()) != by && code.person_caller(&id)?.is_some_and(|c| Code::can_read(&c, r)) {
                out.push(id);
            }
        }
        if last || out.len() as i64 >= WATCH_FANOUT {
            break;
        }
    }
    Ok(out)
}

/// Each of `to`'s inbox rows for a release published, in the publishing write.
fn tell_watchers(c: &code_sql::Conn<'_>, to: &[String], repo: &str, release: &str, by: Option<&str>) -> code_sql::Result<()> {
    for id in to {
        crate::inbox::put(c, id, "released", "release", release, repo, by.unwrap_or("roll"), None)?;
    }
    Ok(())
}

/// `GET /releases/watch` → `{watching}`: whether the signed-in caller watches the repo's releases.
async fn watching(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let on = match crate::inbox::person(&code, &caller)? {
        Some(me) => !code.db.sql().query("SELECT 1 FROM release_watches WHERE repo_id = ? AND owner_id = ?", params![r.id, me], |a| a.get::<_, i64>(0))?.is_empty(),
        None => false,
    };
    Ok(Json(json!({ "watching": on })))
}

/// The signed-in person (only a person has an inbox to watch into).
fn watcher(code: &Code, caller: &Caller) -> Result<String> {
    crate::inbox::person(code, caller)?.ok_or_else(|| Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::RELEASE_WATCH.into()))
}

/// `PUT /releases/watch` → 204: the caller watches the repo's releases (anyone who reads it).
async fn watch(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<StatusCode> {
    let r = code.readable(&caller, &owner, &repo)?;
    let me = watcher(&code, &caller)?;
    code.db.sql().write(|c| {
        Ok::<_, Error>(c.execute("INSERT INTO release_watches (owner_id, repo_id, at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING", params![me, r.id, code_store::now_ms()])?)
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /releases/watch` → 204: no longer.
async fn unwatch(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<StatusCode> {
    let r = code.readable(&caller, &owner, &repo)?;
    let me = watcher(&code, &caller)?;
    code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_watches WHERE repo_id = ? AND owner_id = ?", params![r.id, me])?))?;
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

/// A file name a release may hold: 1–255 characters, no `/`, `\`, `:`, NUL or control character,
/// not `.` or `..`, a Windows device name or ending in a dot or space (it's a download's name too).
fn valid_asset_name(n: &str) -> bool {
    // A name any machine saves as given: no drive or stream (`:`), none of Windows' devices
    // (`CON`, `nul.txt`), no trailing dot or space (Windows drops them).
    let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    !n.is_empty()
        && n.chars().count() <= 255
        && n != "."
        && n != ".."
        && !device
        && !n.ends_with(['.', ' '])
        && !n.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}

#[derive(Deserialize)]
struct AssetName {
    name: String,
    /// The release's file (its id) this one takes the place of once its bytes are in.
    #[serde(default)]
    replaces: Option<String>,
    /// The client's own key for this upload (1-100 letters, digits, `-` or `_`): sending it again
    /// with the same key answers the file it stored.
    #[serde(default)]
    key: Option<String>,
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
    let key = q.key.as_deref().map(str::trim).filter(|k| !k.is_empty());
    if let Some(k) = key {
        if k.len() > 100 || !k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
            return Err(Error::Invalid("key is 1-100 letters, digits, - or _".into()));
        }
        // Sent again (its answer lost): the file this key stored, not a 409.
        let stored: Option<Value> = code
            .db
            .sql()
            .query_row(
                "SELECT id, name, size, content_type, downloads, created_ms, sha256 FROM release_assets WHERE release_id = ? AND upload_key = ? AND name = ? AND state = 'ready'",
                params![x.id, k, name],
                |a| {
                    Ok(json!({ "id": a.get::<_, String>(0)?, "name": a.get::<_, String>(1)?, "size": a.get::<_, i64>(2)?, "content_type": a.get::<_, String>(3)?,
                        "downloads": a.get::<_, i64>(4)?, "created_at": a.get::<_, i64>(5)? / 1000, "digest": digest(a.get(6)?) }))
                },
            )
            .optional()?;
        if let Some(stored) = stored {
            return Ok((StatusCode::CREATED, Json(stored)));
        }
    }
    // What earlier uploads or deletions of this repo left half done goes first.
    sweep(&code, &r.id).await;
    let content_type = content_type_of(&headers);
    // A body that says it's too big is refused before a byte is read (a browser shows this 413;
    // one cut off midway reads as a network error).
    let declared: Option<u64> = headers.get(axum::http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    if declared.is_some_and(|n| n > MAX_ASSET) {
        return Err(too_big());
    }
    let by = code.credit(&caller).map(|c| c.owner_id);
    let (asset, object, now) = reserve(&code, &r, &x, &name, &content_type, declared, None, by.as_deref(), q.replaces.as_deref(), key)?;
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
    let uploaded = code.objects.upload(&object, tokio_util::io::StreamReader::new(counted)).await;
    let sha256 = hex::encode(std::mem::take(&mut *hasher.lock().unwrap_or_else(|e| e.into_inner())).finalize());
    let done = match uploaded {
        Ok(size) => code.db.sql().write(|c| {
            // The release (and so this row) may have gone meanwhile; the repo's bytes are counted
            // again with this file's real size, the one it replaces given up first.
            let alive: i64 = c.query_row("SELECT COUNT(*) FROM release_assets WHERE id = ? AND state = 'uploading'", params![asset], |a| a.get(0))?;
            if alive == 0 {
                return Err(Error::Coded(409, "asset_exists", format!("{} is gone", x.tag)));
            }
            let gone = take_place(c, &asset)?;
            let held: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM release_assets WHERE repo_id = ? AND id <> ? AND state <> 'deleting'", params![r.id, asset], |a| a.get(0))?;
            if held + size as i64 > MAX_REPO_ASSET_BYTES {
                return Err(repo_full());
            }
            c.execute("UPDATE release_assets SET size = ?, sha256 = ?, state = 'ready' WHERE id = ? AND state = 'uploading'", params![size as i64, sha256, asset])?;
            Ok((size, gone))
        }),
        Err(e) => Err(if format!("{e:#}").contains(TOO_BIG) {
            too_big()
        } else {
            Error::Internal(e)
        }),
    };
    match done {
        Ok((size, gone)) => {
            drop_replaced(&code, gone).await;
            Ok((
                StatusCode::CREATED,
                Json(json!({ "id": asset, "name": name, "size": size, "content_type": content_type, "downloads": 0, "created_at": now / 1000, "digest": digest(Some(sha256)) })),
            ))
        }
        Err(e) => {
            // Not stored: the object, then its row (a crash in between is the sweep's).
            let _ = code.objects.delete(&object).await;
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ?", params![asset])?));
            Err(e)
        }
    }
}

/// The file a replacement is ready to take the place of, in its finishing write: that one goes to
/// 'deleting' (giving up its name), and this one takes the name. Returns the one replaced (its id,
/// object key, size and part size) for its bytes to go after the write. 409 when another file took
/// the name meanwhile (the one replaced was deleted, then the name used again).
#[allow(clippy::type_complexity)]
fn take_place(c: &code_sql::Conn<'_>, asset: &str) -> Result<Option<(String, String, i64, Option<i64>)>> {
    let (replaces, takes, release): (Option<String>, Option<String>, String) =
        c.query_row("SELECT replaces, takes_name, release_id FROM release_assets WHERE id = ?", params![asset], |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?)))?;
    let (Some(old), Some(name)) = (replaces, takes) else { return Ok(None) };
    let gone: Option<(String, i64, Option<i64>)> = c
        .query_row("SELECT object_key, size, part_size FROM release_assets WHERE id = ? AND release_id = ? AND state = 'ready'", params![old, release], |a| {
            Ok((a.get(0)?, a.get(1)?, a.get(2)?))
        })
        .optional()?;
    if gone.is_some() {
        c.execute("UPDATE release_assets SET state = 'deleting', name = id, created_ms = ? WHERE id = ?", params![code_store::now_ms(), old])?;
    }
    let taken: i64 = c.query_row("SELECT COUNT(*) FROM release_assets WHERE release_id = ? AND name = ? AND id <> ?", params![release, name, asset], |a| a.get(0))?;
    if taken > 0 {
        return Err(Error::Coded(409, "asset_exists", format!("another file took the name {name}")));
    }
    c.execute("UPDATE release_assets SET name = ?, replaces = NULL, takes_name = NULL WHERE id = ?", params![name, asset])?;
    Ok(gone.map(|(key, size, part_size)| (old, key, size, part_size)))
}

/// What [`take_place`] replaced: its bytes, then its row (a crash between is the sweep's).
async fn drop_replaced(code: &Code, gone: Option<(String, String, i64, Option<i64>)>) {
    if let Some((old, key, size, part_size)) = gone {
        part_hashes().remove(&old);
        if delete_bytes(code, &key, size, part_size).await.is_ok() {
            let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ? AND state = 'deleting'", params![old])?));
        }
    }
}

/// The `Content-Type` a file keeps: the request's, else application/octet-stream.
fn content_type_of(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 200)
        .unwrap_or("application/octet-stream")
        .to_string()
}

/// A file's row, 'uploading', before any of its bytes: it holds the name and a place in the
/// limits, and if the bytes never finish (a disconnect, a crash) the sweep finds it and takes its
/// object(s). One whose bytes come in parts (`part_size`) holds its declared `size` from the start.
#[allow(clippy::too_many_arguments)]
fn reserve(
    code: &Code,
    r: &crate::model::RepoRow,
    x: &Row,
    name: &str,
    content_type: &str,
    declared: Option<u64>,
    part_size: Option<u64>,
    by: Option<&str>,
    replaces: Option<&str>,
    upload_key: Option<&str>,
) -> Result<(String, String, i64)> {
    let asset = new_id("ras");
    let key = format!("{}{asset}", assets_prefix(&r.id));
    let now = code_store::now_ms();
    let held_size = if part_size.is_some() { declared.unwrap_or(0) as i64 } else { 0 };
    code.db.sql().write(|c| {
        if one_in(c, &r.id, &x.id)?.is_none() {
            return Err(Error::NotFound(format!("release {}", x.id)));
        }
        // A replacement: the file it takes the place of must be the release's, ready, of this name,
        // and it counts for neither the name nor the limits (it goes when this one's in).
        let old = match replaces {
            Some(old) => {
                let had: Option<String> =
                    c.query_row("SELECT name FROM release_assets WHERE id = ? AND release_id = ? AND state = 'ready'", params![old, x.id], |a| a.get(0)).optional()?;
                match had {
                    Some(n) if n == name => old,
                    Some(n) => return Err(Error::Invalid(format!("{old} is {n}, not {name}"))),
                    None => return Err(Error::NotFound(format!("asset {old}"))),
                }
            }
            None => "",
        };
        let (count, taken, held): (i64, i64, i64) = c.query_row(
            "SELECT (SELECT COUNT(*) FROM release_assets WHERE release_id = ? AND state <> 'deleting' AND id <> ?), \
                    (SELECT COUNT(*) FROM release_assets WHERE release_id = ? AND name = ? AND id <> ?), \
                    (SELECT COALESCE(SUM(size), 0) FROM release_assets WHERE repo_id = ? AND state <> 'deleting' AND id <> ?)",
            params![x.id, old, x.id, name, old, r.id, old],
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
        // A replacement is named by its own id until it takes the other's place.
        let (row_name, takes) = if replaces.is_some() { (asset.as_str(), Some(name)) } else { (name, None) };
        c.execute(
            "INSERT INTO release_assets (id, release_id, repo_id, name, size, content_type, object_key, uploaded_by, created_ms, state, part_size, replaces, takes_name, upload_key) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'uploading', ?, ?, ?, ?)",
            params![asset, x.id, r.id, row_name, held_size, content_type, key, by, now, part_size.map(|p| p as i64), replaces, takes, upload_key],
        )?;
        Ok(())
    })?;
    Ok((asset, key, now))
}

/// A file's part, at most (under Cloudflare's 100 MB request limit in front of api.roll.sh).
pub const MAX_PART: u64 = 64 << 20;
/// The most parts one file comes in.
const MAX_PARTS: u64 = 10_000;

/// Part `n`'s object of a file whose bytes came in parts.
fn part_key(key: &str, n: u64) -> String {
    format!("{key}.p{n}")
}

/// How many parts a file of `size` comes in, `part_size` each (the last may be shorter).
fn part_count(size: u64, part_size: u64) -> u64 {
    size.div_ceil(part_size)
}

/// Delete a file's bytes: its one object, or each of its parts.
async fn delete_bytes(code: &Code, key: &str, size: i64, part_size: Option<i64>) -> anyhow::Result<()> {
    match part_size.filter(|p| *p > 0) {
        None => code.objects.delete(key).await,
        Some(p) => {
            for n in 0..part_count(size.max(0) as u64, p as u64) {
                code.objects.delete(&part_key(key, n)).await?;
            }
            Ok(())
        }
    }
}

/// A file's bytes `range` (of `size`) as one stream: its object, or the parts it spans in turn.
async fn bytes_stream(
    code: &Code,
    key: &str,
    size: u64,
    part_size: Option<u64>,
    range: std::ops::Range<u64>,
) -> anyhow::Result<Option<futures::stream::BoxStream<'static, anyhow::Result<axum::body::Bytes>>>> {
    use futures::{StreamExt, TryStreamExt};
    let Some(p) = part_size.filter(|p| *p > 0) else {
        let whole = range.start == 0 && range.end == size;
        return Ok(code.objects.get_stream(key, if whole { None } else { Some(range) }).await?.map(|(s, _)| s));
    };
    // Each part the range touches, with the bytes of it the range wants.
    let pieces: Vec<(String, std::ops::Range<u64>)> = (range.start / p..range.end.div_ceil(p))
        .map(|n| {
            let (from, to) = (n * p, ((n + 1) * p).min(size));
            (part_key(key, n), range.start.max(from) - from..range.end.min(to) - from)
        })
        .collect();
    let objects = code.objects.clone();
    let stream = futures::stream::iter(pieces)
        .then(move |(k, r)| {
            let objects = objects.clone();
            async move {
                match objects.get_stream(&k, Some(r)).await? {
                    Some((s, _)) => Ok(s),
                    None => Err(anyhow::anyhow!("{k} is missing")),
                }
            }
        })
        .try_flatten()
        .boxed();
    Ok(Some(stream))
}

/// The SHA-256 of a file in parts as far as its parts came in order, on this node, so finishing it
/// reads nothing again. A part out of order, sent again after it was stored, or sent alongside
/// another part of the file taints it for good: the stored bytes might not be the hashed ones, so
/// finishing reads the parts once to hash them. A part that failed leaves it as it was.
struct Carry {
    /// The part the hash goes on with.
    next: u64,
    hash: Sha256,
    tainted: bool,
}

static PART_HASHES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Carry>>> = std::sync::LazyLock::new(Default::default);

fn part_hashes() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, Carry>> {
    PART_HASHES.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Deserialize)]
struct NewUpload {
    name: String,
    size: u64,
    part_size: Option<u64>,
    /// The file's type (the request has no body to carry it), else the request's.
    content_type: Option<String>,
    /// The release's file (its id) this one takes the place of once it's finished.
    replaces: Option<String>,
}

/// `POST /releases/{id}/assets/uploads?name=&size=&part_size=&content_type=`: a file whose bytes come in parts
/// (each its own request, under a proxy's body limit, and each one sent again if it failed):
/// its row is made 'uploading' at once, holding the name and `size` in the limits. Writers, never
/// a bot.
async fn begin_upload(
    State(code): S,
    caller: Caller,
    Path((owner, repo, id)): Path<(String, String, String)>,
    Query(q): Query<NewUpload>,
    headers: axum::http::HeaderMap,
) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let x = one(&code, &r.id, "id", &id)?.ok_or_else(|| Error::NotFound(format!("release {id}")))?;
    let name = q.name.trim().to_string();
    if !valid_asset_name(&name) {
        return Err(Error::Invalid(format!("{name:?} isn't a file name a release holds")));
    }
    if q.size > MAX_ASSET {
        return Err(too_big());
    }
    let part_size = q.part_size.unwrap_or(MAX_PART);
    if q.size == 0 || part_size == 0 || part_size > MAX_PART || part_count(q.size, part_size) > MAX_PARTS {
        return Err(Error::Invalid(format!("a file in parts is 1 byte to {} GiB, in at most {MAX_PARTS} parts of at most {} MiB", MAX_ASSET >> 30, MAX_PART >> 20)));
    }
    sweep(&code, &r.id).await;
    let by = code.credit(&caller).map(|c| c.owner_id);
    let content_type = q.content_type.filter(|t| !t.is_empty() && t.len() <= 200).unwrap_or_else(|| content_type_of(&headers));
    let (asset, _, _) = reserve(&code, &r, &x, &name, &content_type, Some(q.size), Some(part_size), by.as_deref(), q.replaces.as_deref(), None)?;
    Ok((StatusCode::CREATED, Json(json!({ "id": asset, "name": name, "size": q.size, "part_size": part_size, "parts": part_count(q.size, part_size) }))))
}

/// A file in parts in `state` ('uploading', or 'completing' while it's finished): (its object key,
/// size, part size).
fn in_parts(code: &Code, r: &crate::model::RepoRow, release: &str, asset: &str, state: &str) -> Result<(String, u64, u64)> {
    code.db
        .sql()
        .query_row(
            "SELECT object_key, size, part_size FROM release_assets WHERE id = ? AND release_id = ? AND repo_id = ? AND state = ? AND part_size IS NOT NULL",
            params![asset, release, r.id, state],
            |a| Ok((a.get::<_, String>(0)?, a.get::<_, i64>(1)?.max(0) as u64, a.get::<_, i64>(2)?.max(1) as u64)),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("upload {asset}")))
}

/// `PUT /releases/{id}/assets/{asset}/parts/{n}` <the part's bytes>: part `n` (from 0) of a file in
/// parts, exactly its length (`part_size`, the last one what's left); sending it again replaces it.
/// Each part renews the file's hour before the sweep may take it.
async fn put_part(
    State(code): S,
    caller: Caller,
    parts: axum::http::request::Parts,
    Path((owner, repo, id, asset, n)): Path<(String, String, String, String, u64)>,
    body: axum::body::Body,
) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    // Live before the state is read: finishing the file marks it 'completing' and then looks for a
    // part going up, so either this sees 'completing' or finishing sees this and waits.
    let _live = Live::hold(&asset);
    let alongside = Live::count(&asset) > 1;
    let (key, size, part_size) = in_parts(&code, &r, &id, &asset, "uploading")?;
    let count = part_count(size, part_size);
    if n >= count {
        return Err(Error::Invalid(format!("{asset} comes in {count} parts, numbered from 0")));
    }
    let want = if n + 1 == count { size - n * part_size } else { part_size };
    let declared: Option<u64> = parts.headers.get(axum::http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    if declared.is_some_and(|d| d != want) {
        return Err(Error::Invalid(format!("part {n} is {want} bytes")));
    }
    let _slot = match code.stream_permit(crate::api::stream_key(&code, &caller, &parts)) {
        Ok(p) => p,
        Err(resp) => return Err(Error::Coded(429, "too_many_streams", resp_text(*resp).await)),
    };
    // Hashed on from where the parts before it left off, when they came in order and alone.
    let carried = {
        let mut hashes = part_hashes();
        match hashes.get_mut(&asset) {
            Some(c) if !c.tainted && !alongside && c.next == n => Some(c.hash.clone()),
            Some(c) => {
                c.tainted = true;
                None
            }
            None if n == 0 && !alongside => Some(<Sha256 as Digest>::new()),
            None => {
                hashes.insert(asset.clone(), Carry { next: 0, hash: <Sha256 as Digest>::new(), tainted: true });
                None
            }
        }
    };
    let hasher = carried.map(|h| Arc::new(std::sync::Mutex::new(h)));
    let hashing = hasher.clone();
    let mut seen = 0u64;
    let counted = futures::StreamExt::map(body.into_data_stream(), move |chunk| {
        let chunk = chunk.map_err(std::io::Error::other)?;
        seen += chunk.len() as u64;
        if seen > want {
            return Err(std::io::Error::other(TOO_BIG));
        }
        if let Some(h) = &hashing {
            h.lock().unwrap_or_else(|e| e.into_inner()).update(&chunk);
        }
        Ok::<_, std::io::Error>(chunk)
    });
    let object = part_key(&key, n);
    let stored = code.objects.upload(&object, tokio_util::io::StreamReader::new(counted)).await;
    let wrong = |e: Error| async {
        let _ = code.objects.delete(&object).await;
        Err(e)
    };
    match stored {
        Ok(got) if got == want => {}
        Ok(_) => return wrong(Error::Invalid(format!("part {n} is {want} bytes"))).await,
        Err(e) if format!("{e:#}").contains(TOO_BIG) => return wrong(Error::Invalid(format!("part {n} is {want} bytes"))).await,
        Err(e) => return wrong(Error::Internal(e)).await,
    }
    // Still going up: its hour starts again. A file deleted meanwhile takes this part with it; one
    // being finished (it saw this part going up and is backing off) keeps it.
    let alive = code.db.sql().write(|c| Ok::<_, Error>(c.execute("UPDATE release_assets SET created_ms = ? WHERE id = ? AND state = 'uploading'", params![code_store::now_ms(), asset])?))?;
    if alive == 0 {
        let state: Option<String> = code.db.sql().query_row("SELECT state FROM release_assets WHERE id = ?", params![asset], |a| a.get(0)).optional()?;
        if matches!(state.as_deref(), None | Some("deleting")) {
            return wrong(Error::NotFound(format!("upload {asset}"))).await;
        }
    }
    if let Some(h) = hasher {
        let h = std::mem::take(&mut *h.lock().unwrap_or_else(|e| e.into_inner()));
        let mut hashes = part_hashes();
        let c = hashes.entry(asset.clone()).or_insert(Carry { next: n, hash: <Sha256 as Digest>::new(), tainted: false });
        if !c.tainted && c.next == n {
            *c = Carry { next: n + 1, hash: h, tainted: false };
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /releases/{id}/assets/{asset}/complete`: a file in parts is whole: every part there at its
/// length (409 `parts_missing` naming the ones that aren't), none still going up (409
/// `parts_in_flight`), its SHA-256 taken, and it's ready. It's 'completing' meanwhile: no part is
/// stored once it is, and any refusal puts it back to 'uploading'.
async fn complete_upload(State(code): S, caller: Caller, parts: axum::http::request::Parts, Path((owner, repo, id, asset)): Path<(String, String, String, String)>) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let claimed = code.db.sql().write(|c| {
        Ok::<_, Error>(c.execute(
            "UPDATE release_assets SET state = 'completing' WHERE id = ? AND release_id = ? AND repo_id = ? AND state = 'uploading' AND part_size IS NOT NULL",
            params![asset, id, r.id],
        )?)
    })?;
    if claimed == 0 {
        return Err(Error::NotFound(format!("upload {asset}")));
    }
    let _live = Live::hold(&asset);
    // Back to going up unless it's finished: a refusal, or the request cut off midway (the tab
    // closed, a proxy's time up), never leaves it 'completing' with nothing to finish it.
    let mut back = Completing { code: &code, asset: &asset, finished: false };
    let finished = finish(&code, &caller, &parts, &r, &id, &asset).await;
    back.finished = finished.is_ok();
    finished
}

/// A file being finished: put back to 'uploading' when dropped unfinished.
struct Completing<'a> {
    code: &'a Code,
    asset: &'a str,
    finished: bool,
}

impl Drop for Completing<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.code.db.sql().write(|c| Ok::<_, Error>(c.execute("UPDATE release_assets SET state = 'uploading' WHERE id = ? AND state = 'completing'", params![self.asset])?));
        }
    }
}

/// [`complete_upload`]'s work once the file is 'completing'.
async fn finish(code: &Arc<Code>, caller: &Caller, parts: &axum::http::request::Parts, r: &crate::model::RepoRow, id: &str, asset: &str) -> Result<(StatusCode, Json<Value>)> {
    use futures::StreamExt;
    if Live::count(asset) > 1 {
        return Err(Error::Coded(409, "parts_in_flight", format!("parts of {asset} are still going up; finish it once they're in")));
    }
    let (key, size, part_size) = in_parts(code, r, id, asset, "completing")?;
    let count = part_count(size, part_size);
    let mut missing = Vec::new();
    for n in 0..count {
        let want = if n + 1 == count { size - n * part_size } else { part_size };
        if code.objects.size(&part_key(&key, n)).await.map_err(Error::Internal)? != Some(want) {
            missing.push(n.to_string());
        }
    }
    if !missing.is_empty() {
        return Err(Error::Coded(409, "parts_missing", format!("parts {} aren't there yet", missing.join(", "))));
    }
    let carried = part_hashes().remove(asset).filter(|c| !c.tainted && c.next == count).map(|c| c.hash);
    let sha256 = match carried {
        Some(h) => hex::encode(h.finalize()),
        None => {
            // The parts came out of order, again or together: read them once, in order, to hash them.
            let _slot = match code.stream_permit(crate::api::stream_key(code, caller, parts)) {
                Ok(p) => p,
                Err(resp) => return Err(Error::Coded(429, "too_many_streams", resp_text(*resp).await)),
            };
            let mut h = <Sha256 as Digest>::new();
            let mut stream = bytes_stream(code, &key, size, Some(part_size), 0..size).await.map_err(Error::Internal)?.ok_or_else(|| Error::NotFound(format!("upload {asset}")))?;
            while let Some(chunk) = stream.next().await {
                h.update(&chunk.map_err(Error::Internal)?);
            }
            hex::encode(h.finalize())
        }
    };
    let (name, content_type, created, gone): (String, String, i64, _) = code.db.sql().write(|c| {
        let alive: i64 = c.query_row("SELECT COUNT(*) FROM release_assets WHERE id = ? AND state = 'completing'", params![asset], |a| a.get(0))?;
        if alive == 0 {
            return Err(Error::NotFound(format!("upload {asset}")));
        }
        let gone = take_place(c, asset)?;
        let held: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM release_assets WHERE repo_id = ? AND id <> ? AND state <> 'deleting'", params![r.id, asset], |a| a.get(0))?;
        if held + size as i64 > MAX_REPO_ASSET_BYTES {
            return Err(repo_full());
        }
        c.execute("UPDATE release_assets SET sha256 = ?, state = 'ready' WHERE id = ? AND state = 'completing'", params![sha256, asset])?;
        let (name, content_type, created) = c.query_row("SELECT name, content_type, created_ms FROM release_assets WHERE id = ?", params![asset], |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?)))?;
        Ok((name, content_type, created, gone))
    })?;
    drop_replaced(code, gone).await;
    Ok((StatusCode::CREATED, Json(json!({ "id": asset, "name": name, "size": size, "content_type": content_type, "downloads": 0, "created_at": created / 1000, "digest": digest(Some(sha256)) }))))
}

/// How long a file may stay half uploaded, with no upload of it live on this node, before the
/// sweep takes it (a dropped connection, a crash, the repo moving to another node mid-upload).
const HALF_DONE_MS: i64 = 60 * 60 * 1000;

/// The uploads, parts and finishings of files going on on this node, counted by file: the sweep
/// leaves their rows alone, and finishing a file waits for its parts.
static LIVE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, usize>>> = std::sync::LazyLock::new(Default::default);

/// One of a file's requests in [`LIVE`] while it's held.
struct Live(String);

impl Live {
    fn hold(asset: &str) -> Self {
        *LIVE.lock().unwrap_or_else(|e| e.into_inner()).entry(asset.to_string()).or_default() += 1;
        Live(asset.to_string())
    }

    fn count(asset: &str) -> usize {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).get(asset).copied().unwrap_or(0)
    }

    fn is(asset: &str) -> bool {
        Self::count(asset) > 0
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = live.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                live.remove(&self.0);
            }
        }
    }
}

/// Take what a repo's uploads or deletions left half done: every 'deleting' row (its delete was
/// asked for; one that failed is tried again), and 'uploading' or 'completing' rows an hour old
/// that aren't live here. Each row's object goes, then the row. Runs at an upload, on the repo's owner; a repo's
/// deletion takes the rest.
async fn sweep(code: &Code, repo: &str) {
    let cutoff = code_store::now_ms() - HALF_DONE_MS;
    let stale: Vec<(String, String, i64, Option<i64>)> = code
        .db
        .sql()
        .query(
            "SELECT id, object_key, size, part_size FROM release_assets WHERE repo_id = ? AND (state = 'deleting' OR (state IN ('uploading', 'completing') AND created_ms < ?))",
            params![repo, cutoff],
            |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?, a.get(3)?)),
        )
        .unwrap_or_default();
    for (id, key, size, part_size) in stale.into_iter().filter(|(id, ..)| !Live::is(id)) {
        // Claimed first: a file finished since it was read keeps its bytes.
        let claimed = code
            .db
            .sql()
            .write(|c| {
                Ok::<_, Error>(c.execute(
                    "UPDATE release_assets SET state = 'deleting', name = id WHERE id = ? AND (state = 'deleting' OR (state IN ('uploading', 'completing') AND created_ms < ?))",
                    params![id, cutoff],
                )?)
            })
            .unwrap_or(0);
        if claimed == 0 || Live::is(&id) {
            continue;
        }
        part_hashes().remove(&id);
        if delete_bytes(code, &key, size, part_size).await.is_ok() {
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
    #[allow(clippy::type_complexity)]
    let (asset, name, content_type, object, size, sha256, part_size): (String, String, String, String, i64, Option<String>, Option<i64>) = code
        .db
        .sql()
        .query_row(
            &format!("SELECT id, name, content_type, object_key, size, sha256, part_size FROM release_assets WHERE release_id = ? AND {column} = ? AND state = 'ready'"),
            params![x.id, key],
            |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?, a.get(3)?, a.get(4)?, a.get(5)?, a.get(6)?)),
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
        let stream = bytes_stream(code, &object, size, part_size.map(|p| p.max(1) as u64), range.clone().unwrap_or(0..size))
            .await
            .map_err(Error::Internal)?
            .ok_or_else(|| Error::NotFound(format!("release file {key}")))?;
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
pub(crate) fn byte_range(h: Option<&str>, size: u64) -> Option<std::result::Result<std::ops::Range<u64>, ()>> {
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

/// `PATCH /releases/{id}/assets/{asset} {name}` → Asset: a release's file renamed (GitHub's asset
/// `name`): 400 for a name a release can't hold, 409 `asset_exists` for one another of its files
/// has. Its bytes, digest and downloads stay. Writers, never a bot.
async fn rename_asset(State(code): S, caller: Caller, Path((owner, repo, id, asset)): Path<(String, String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    let q: AssetName = parsed(b)?;
    let name = q.name.trim().to_string();
    if !valid_asset_name(&name) {
        return Err(Error::Invalid(format!("{name:?} isn't a file name a release holds")));
    }
    let row: Value = code.db.sql().write(|c| {
        let tag: Option<String> = c
            .query_row(
                "SELECT r.tag FROM release_assets a JOIN releases r ON r.id = a.release_id WHERE a.id = ? AND a.release_id = ? AND a.repo_id = ? AND a.state = 'ready'",
                params![asset, id, r.id],
                |a| a.get(0),
            )
            .optional()?;
        let Some(tag) = tag else { return Err(Error::NotFound(format!("asset {asset}"))) };
        // Checked first: the name's uniqueness is the table's, and a failed statement ends the write.
        let taken: i64 = c.query_row("SELECT COUNT(*) FROM release_assets WHERE release_id = ? AND name = ? AND id <> ?", params![id, name, asset], |a| a.get(0))?;
        if taken > 0 {
            return Err(Error::Coded(409, "asset_exists", format!("{tag} has a file named {name}")));
        }
        c.execute("UPDATE release_assets SET name = ? WHERE id = ?", params![name, asset])?;
        Ok(c.query_row("SELECT id, name, size, content_type, downloads, created_ms, sha256 FROM release_assets WHERE id = ?", params![asset], |a| {
            Ok(json!({ "id": a.get::<_, String>(0)?, "name": a.get::<_, String>(1)?, "size": a.get::<_, i64>(2)?, "content_type": a.get::<_, String>(3)?,
                "downloads": a.get::<_, i64>(4)?, "created_at": a.get::<_, i64>(5)? / 1000, "digest": digest(a.get(6)?) }))
        })?)
    })?;
    Ok(Json(row))
}

/// `DELETE /releases/{id}/assets/{asset}`: the file goes (its object once its row is gone).
async fn remove_asset(State(code): S, caller: Caller, Path((owner, repo, id, asset)): Path<(String, String, String, String)>) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    refuse_bot(&caller)?;
    // Marked 'deleting' (gone from view at once), then its object, then its row: a crash or a failed
    // delete between leaves a row the repo's next upload finishes, never an object nothing names.
    // A file still going up may go too (an upload in parts cancelled): its upload then fails.
    let key: Option<(String, i64, Option<i64>)> = code.db.sql().write(|c| {
        let key: Option<(String, i64, Option<i64>)> = c
            .query_row(
                "SELECT object_key, size, part_size FROM release_assets WHERE id = ? AND release_id = ? AND repo_id = ? AND state IN ('ready', 'uploading', 'completing')",
                params![asset, id, r.id],
                |a| Ok((a.get(0)?, a.get(1)?, a.get(2)?)),
            )
            .optional()?;
        if key.is_some() {
            // Its name (and its place in the limits) is free at once: the row keeps only its object.
            c.execute("UPDATE release_assets SET state = 'deleting', name = id, created_ms = ? WHERE id = ?", params![code_store::now_ms(), asset])?;
        }
        Ok::<_, Error>(key)
    })?;
    let (key, size, part_size) = key.ok_or_else(|| Error::NotFound(format!("asset {asset}")))?;
    part_hashes().remove(&asset);
    if delete_bytes(&code, &key, size, part_size).await.is_ok() {
        code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM release_assets WHERE id = ?", params![asset])?))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::{byte_range, valid_asset_name, valid_tag};

    #[test]
    fn file_names_any_machine_saves() {
        for ok in ["tool-linux.zip", "notes v2.txt", "发布说明.pdf", ".env.example", "com10.txt", "console.log"] {
            assert!(valid_asset_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "D:evil.exe", "file:stream", "CON", "nul.txt", "Com1", "lpt9.log", "trailing.", "trailing ", "tab\tname"] {
            assert!(!valid_asset_name(bad), "{bad:?}");
        }
    }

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
