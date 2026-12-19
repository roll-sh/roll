//! Images in comments (GitHub's paste, drop or pick into a comment box): a repo's own pictures,
//! uploaded by anyone who may comment on it and read by anyone who reads it. Each is one object
//! under the repo's prefix, never rewritten, and goes with the repo. A picture counts against the
//! repo once something written there links it; one nothing links a day after it went up is swept
//! ([`Code::sweep_attachments`]), so a stranger's uploads can't fill a public repo. Only pictures a browser shows
//! safely: PNG, JPEG, GIF and WebP, told by their bytes (never by what the client says; no SVG,
//! which can carry script).

use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use roll_crypto::sha2::{Digest, Sha256};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A repo's pictures in comments: the object `code/attachments/<repo>/<id>` holds the bytes.
CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    by_id TEXT,
    name TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS attachments_repo ON attachments (repo_id);
CREATE INDEX IF NOT EXISTS attachments_by ON attachments (by_id, created_ms);
"#;
// `linked` (db.rs's migrations): 1 once a comment, a review, a description or release notes in the
// repo links it (what counts against the repo); 0 until the sweep finds it linked, or drops it.

/// The largest picture (GitHub's is 10 MB).
pub const MAX_IMAGE: usize = 10 << 20;
/// What one person (or bot) uploads in a day, every repo together.
pub const MAX_DAY_BYTES: i64 = 200 << 20;
/// How many pictures one person (or bot) uploads in a day: small ones too add up to rows.
pub const MAX_DAY_COUNT: i64 = 300;
/// What one repo holds, every picture something links together.
pub const MAX_REPO_BYTES: i64 = 2 << 30;
/// What someone who can't write a repo uploads there in a day (a reader of a public repo).
pub const MAX_OUTSIDE_DAY_BYTES: i64 = 20 << 20;
/// How many pictures someone who can't write a repo uploads there in a day.
pub const MAX_OUTSIDE_DAY_COUNT: i64 = 20;
/// What someone who doesn't write a repo holds there in pictures, linked or not, everyone together:
/// strangers never fill [`MAX_REPO_BYTES`].
pub const MAX_OUTSIDE_REPO_BYTES: i64 = 256 << 20;
/// How long a picture nothing links is kept (a comment drafted over days keeps its picture).
pub const KEEP_UNLINKED_MS: i64 = 7 * DAY_MS;
/// How often the sweep looks for pictures nothing links.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(3600);
/// Most pictures one sweep looks at.
const SWEEP_MAX: i64 = 500;
const MAX_NAME: usize = 200;
const DAY_MS: i64 = 86_400_000;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/repos/{owner}/{repo}/attachments", get(list).post(upload))
        .route("/v1/code/repos/{owner}/{repo}/attachments/{id}", get(download).delete(remove))
}

/// Where a repo's pictures live in object storage: theirs alone (keys carry roll's own ids).
pub(crate) fn prefix(repo_id: &str) -> String {
    format!("code/attachments/{repo_id}/")
}

/// The picture's type by its first bytes: what a browser shows as an image and nothing else.
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[derive(Deserialize)]
struct Named {
    /// The file's name as the person had it (`screenshot.png`): the picture's alt text.
    #[serde(default)]
    name: Option<String>,
}

/// `POST /repos/{owner}/{repo}/attachments?name=`: a picture, its bytes the request's body.
/// Whoever may comment on the repo (a person or a bot that reads it; [`uploader`]). 413 past [`MAX_IMAGE`] or a
/// quota, 415 for anything but PNG, JPEG, GIF or WebP.
async fn upload(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Query(q): Query<Named>, body: axum::body::Body) -> Result<(StatusCode, Json<Value>)> {
    let r = code.readable(&caller, &owner, &repo)?;
    let by = uploader(&code, &caller, &r)?;
    let outside = !Code::writes(&caller, &r);
    let name: String = q.name.as_deref().unwrap_or("").trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let name = if name.is_empty() { "image".to_string() } else { name };
    // Read whole, at most one byte past the limit: pictures are small, and nothing is stored
    // until it's known to be one.
    let bytes = axum::body::to_bytes(body, MAX_IMAGE + 1).await.map_err(|_| too_large())?;
    if bytes.len() > MAX_IMAGE {
        return Err(too_large());
    }
    let content_type = image_type(&bytes).ok_or_else(|| Error::Coded(415, "not_an_image", "a comment's picture is a PNG, JPEG, GIF or WebP".into()))?;
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let id = new_id("att");
    let size = bytes.len() as i64;
    let now = code_store::now_ms();
    let key = format!("{}{id}", prefix(&r.id));
    // The bytes first, then the row: a crash in between leaves an object no row counts (the repo's
    // prefix still takes it with the repo), never a row that reads as missing.
    code.objects.put(&key, bytes).await.map_err(Error::Internal)?;
    // The quotas and the row in one write: two uploads at once can't both take the last room.
    let kept = code.db.sql().write(|c| {
        let held: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM attachments WHERE repo_id = ? AND linked = 1", params![r.id], |x| x.get(0))?;
        if held + size > MAX_REPO_BYTES {
            return Err(Error::Coded(413, "repo_attachments_full", format!("a repo's pictures are at most {} GiB together", MAX_REPO_BYTES >> 30)));
        }
        let (count, today): (i64, i64) =
            c.query_row("SELECT COUNT(*), COALESCE(SUM(size), 0) FROM attachments WHERE by_id = ? AND created_ms > ?", params![by, now - DAY_MS], |x| Ok((x.get(0)?, x.get(1)?)))?;
        if count >= MAX_DAY_COUNT || today + size > MAX_DAY_BYTES {
            return Err(Error::Coded(413, "attachments_quota", format!("one uploads at most {MAX_DAY_COUNT} pictures, {} MiB, a day", MAX_DAY_BYTES >> 20)));
        }
        if outside {
            let (count, today): (i64, i64) = c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM attachments WHERE by_id = ? AND repo_id = ? AND created_ms > ?",
                params![by, r.id, now - DAY_MS],
                |x| Ok((x.get(0)?, x.get(1)?)),
            )?;
            let outsiders: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM attachments WHERE repo_id = ? AND outside = 1", params![r.id], |x| x.get(0))?;
            if outsiders + size > MAX_OUTSIDE_REPO_BYTES {
                return Err(Error::Coded(413, "repo_attachments_full", format!("pictures from people who don't write {} are at most {} MiB there together", r.full_name(), MAX_OUTSIDE_REPO_BYTES >> 20)));
            }
            if count >= MAX_OUTSIDE_DAY_COUNT || today + size > MAX_OUTSIDE_DAY_BYTES {
                return Err(Error::Coded(
                    413,
                    "attachments_quota",
                    format!("someone who doesn't write {} uploads at most {MAX_OUTSIDE_DAY_COUNT} pictures, {} MiB, a day there", r.full_name(), MAX_OUTSIDE_DAY_BYTES >> 20),
                ));
            }
        }
        c.execute(
            "INSERT INTO attachments (id, repo_id, by_id, name, content_type, size, sha256, created_ms, linked, outside) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
            params![id, r.id, by, name, content_type, size, sha256, now, outside as i64],
        )?;
        Ok(())
    });
    if let Err(e) = kept {
        let _ = code.objects.delete(&key).await;
        return Err(e);
    }
    let url = format!("{}/v1/code/repos/{}/attachments/{id}", code.config.api_url.trim_end_matches('/'), r.full_name());
    // Brackets in the alt text would end it early.
    let alt: String = name.chars().filter(|c| !matches!(c, '[' | ']')).collect();
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "name": name, "content_type": content_type, "size": size, "url": url, "markdown": format!("![{alt}]({url})") })),
    ))
}

#[derive(Deserialize)]
struct ListPage {
    /// Only pictures uploaded before this one (its id): the next page.
    before: Option<String>,
}

/// Most pictures a list answers.
const LIST_MAX: i64 = 100;

/// `GET /repos/{owner}/{repo}/attachments?before=` → `{items, linked_bytes, outside_bytes}`: the
/// repo's pictures, newest first (100 a page), for its writers to find one to take down: who
/// uploaded each, its size, and whether something links it (what counts against the repo).
async fn list(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Query(q): Query<ListPage>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    let after: Option<(i64, String)> = match &q.before {
        Some(id) => Some(
            code.db
                .sql()
                .query_row("SELECT created_ms, id FROM attachments WHERE id = ? AND repo_id = ?", params![id, r.id], |x| Ok((x.get(0)?, x.get(1)?)))
                .optional()?
                .ok_or_else(|| Error::Invalid(format!("before: no picture {id}")))?,
        ),
        None => None,
    };
    let (ms, id) = after.unwrap_or((i64::MAX, String::new()));
    let base = code.config.api_url.trim_end_matches('/').to_string();
    let full = r.full_name();
    let items: Vec<Value> = code.db.sql().query(
        "SELECT a.id, a.name, a.content_type, a.size, a.by_id, a.linked, a.outside, a.created_ms, o.name FROM attachments a LEFT JOIN owners o ON o.id = a.by_id \
         WHERE a.repo_id = ? AND (a.created_ms < ? OR (a.created_ms = ? AND a.id < ?) OR ? = '') ORDER BY a.created_ms DESC, a.id DESC LIMIT ?",
        params![r.id, ms, ms, id, id, LIST_MAX],
        |x| {
            let id: String = x.get(0)?;
            let by: Option<String> = x.get(4)?;
            Ok(json!({
                "id": id,
                "name": x.get::<_, String>(1)?,
                "content_type": x.get::<_, String>(2)?,
                "size": x.get::<_, i64>(3)?,
                // A person's name, or a bot's own count (`bot:<id>`) as it was kept.
                "by": x.get::<_, Option<String>>(8)?.or(by),
                "linked": x.get::<_, i64>(5)? != 0,
                "outside": x.get::<_, i64>(6)? != 0,
                "created_at": x.get::<_, i64>(7)? / 1000,
                "url": format!("{base}/v1/code/repos/{full}/attachments/{id}"),
            }))
        },
    )?;
    let (linked, outside): (i64, i64) = code.db.sql().query_row(
        "SELECT COALESCE(SUM(CASE WHEN linked = 1 THEN size ELSE 0 END), 0), COALESCE(SUM(CASE WHEN outside = 1 THEN size ELSE 0 END), 0) FROM attachments WHERE repo_id = ?",
        params![r.id],
        |x| Ok((x.get(0)?, x.get(1)?)),
    )?;
    Ok(Json(json!({ "items": items, "linked_bytes": linked, "outside_bytes": outside })))
}

/// `GET /repos/{owner}/{repo}/attachments/{id}`: the picture, for whoever reads the repo. Served
/// as the image it is and nothing else: no sniffing, no script, kept privately (a CDN caches by
/// extension and keys on no cookie).
async fn download(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>, headers: axum::http::HeaderMap) -> Result<Response> {
    let r = match code.readable(&caller, &owner, &repo) {
        // A renamed or moved repo's pictures keep working where comments link them.
        Err(Error::Moved(to)) => {
            // Only an id roll made goes into the address (`att_` and letters and digits).
            if !id.strip_prefix("att_").is_some_and(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric())) {
                return Err(Error::NotFound(format!("picture {id}")));
            }
            let to = format!("/v1/code/repos/{to}/attachments/{id}");
            return Ok((StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, HeaderValue::from_str(&to).map_err(|e| Error::Internal(e.into()))?)]).into_response());
        }
        r => r?,
    };
    let missing = || Error::NotFound(format!("picture {id}"));
    let (content_type, sha256): (String, String) = code
        .db
        .sql()
        .query_row("SELECT content_type, sha256 FROM attachments WHERE id = ? AND repo_id = ?", params![id, r.id], |x| Ok((x.get(0)?, x.get(1)?)))
        .optional()?
        .ok_or_else(missing)?;
    let etag = format!("\"{sha256}\"");
    let mut res = if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|t| t.trim() == etag)) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let bytes = code.objects.get(&format!("{}{id}", prefix(&r.id))).await.map_err(Error::Internal)?.ok_or_else(missing)?;
        let mut res = bytes.into_response();
        res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_str(&content_type).map_err(|e| Error::Internal(e.into()))?);
        res
    };
    let h = res.headers_mut();
    h.insert(header::ETAG, HeaderValue::from_str(&etag).map_err(|e| Error::Internal(e.into()))?);
    // Never rewritten: a browser keeps it, but only for itself.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("inline"));
    Ok(res)
}

/// Whoever may comment on `r` may upload there: a person, or a bot that reads it (as a comment's
/// author) in a turn that works in `r` (403 `bot_picture_elsewhere` otherwise). Nobody signed in is
/// a 401; the operator, an org's token or an app is nobody to post a picture as (`not_a_person`, as
/// rolld's gate answers first). Who it counts against: the person, or the bot itself (`bot:<id>`,
/// an org's too).
fn uploader(code: &Code, caller: &Caller, r: &crate::model::RepoRow) -> Result<String> {
    code.check_comment(caller, r)?;
    if let Some(b) = caller.bot() {
        let at: Option<String> = match &b.turn {
            Some(t) => code
                .db
                .sql()
                .query_row("SELECT s.repo_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ?", [t.as_str()], |x| x.get(0))
                .optional()?
                .flatten(),
            None => None,
        };
        if at.as_deref() != Some(r.id.as_str()) {
            return Err(Error::Coded(403, "bot_picture_elsewhere", "A bot posts pictures only in the repo its turn works in.".into()));
        }
        return Ok(format!("bot:{}", b.bot.id));
    }
    match caller {
        Caller::Owner { id, .. } if code.db.owner_by_id(id)?.is_some_and(|o| o.kind == crate::model::OwnerKind::User) => Ok(id.clone()),
        _ => Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::PICTURES.into())),
    }
}

/// `DELETE /repos/{owner}/{repo}/attachments/{id}`: a picture taken down (it stops showing where
/// comments link it), by whoever uploaded it or a writer of the repo. 204; 404 for one that isn't
/// the repo's, or the repo for someone who doesn't read it.
async fn remove(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<StatusCode> {
    let r = code.readable(&caller, &owner, &repo)?;
    let by: Option<Option<String>> = code.db.sql().query_row("SELECT by_id FROM attachments WHERE id = ? AND repo_id = ?", params![id, r.id], |x| x.get(0)).optional()?;
    let Some(by) = by else { return Err(Error::NotFound(format!("picture {id}"))) };
    let mine = uploader(&code, &caller, &r).ok().is_some_and(|me| by.as_deref() == Some(me.as_str()));
    if !mine && !Code::writes(&caller, &r) {
        return Err(Error::Forbidden(format!("a picture is taken down by whoever uploaded it or a writer of {}", r.full_name())));
    }
    code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM attachments WHERE id = ? AND repo_id = ?", params![id, r.id])?))?;
    if let Err(e) = code.objects.delete(&format!("{}{id}", prefix(&r.id))).await {
        tracing::warn!(picture = %id, error = %e, "removing a picture's bytes");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Start the sweep of pictures nothing links, on one node at a time. Needs a Tokio runtime.
pub(crate) fn start(code: &Arc<Code>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let weak = Arc::downgrade(code);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SWEEP_EVERY).await;
            let Some(code) = weak.upgrade() else { return };
            if code.singleton("attachments-sweep")
                && let Err(e) = code.sweep_attachments(code_store::now_ms() - KEEP_UNLINKED_MS).await
            {
                tracing::warn!(error = %e, "sweeping pictures nothing links");
            }
        }
    });
}

/// Where a repo's text links a picture: comments, review comments and reviews, descriptions,
/// release notes and milestones (`%` around its address; an id is `att_` and letters and digits:
/// its `_` matches itself among the others).
const LINKS: [&str; 7] = [
    "SELECT 1 FROM milestones WHERE repo_id = ? AND description LIKE ? LIMIT 1",
    "SELECT 1 FROM comments WHERE repo_id = ? AND body LIKE ? AND deleted_at IS NULL LIMIT 1",
    "SELECT 1 FROM review_comments WHERE repo_id = ? AND body LIKE ? AND deleted = 0 LIMIT 1",
    "SELECT 1 FROM reviews WHERE repo_id = ? AND body LIKE ? LIMIT 1",
    "SELECT 1 FROM changes WHERE repo_id = ? AND body LIKE ? LIMIT 1",
    "SELECT 1 FROM work_items WHERE repo_id = ? AND body LIKE ? LIMIT 1",
    "SELECT 1 FROM releases WHERE repo_id = ? AND body LIKE ? LIMIT 1",
];

/// How often a linked picture's link is looked for again (its comment deleted or edited away).
pub const RECHECK_LINKED_MS: i64 = DAY_MS;

impl Code {
    /// Whether anything in `repo` links picture `id` now.
    fn linked(&self, repo: &str, id: &str) -> Result<bool> {
        let pattern = format!("%/attachments/{id}%");
        for sql in LINKS {
            if !self.db.sql().query(sql, params![repo, pattern], |x| x.get::<_, i64>(0))?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The sweep: linked pictures whose link wasn't looked for since `recheck_before_ms` are looked
    /// for again (one nothing links any more stops counting and waits like a new one, from now);
    /// then the pictures nothing linked since before `before_ms` (uploaded, or unlinked, then):
    /// each one something in its repo now links counts from now on; the rest go (their bytes, then
    /// the row). Returns how many went.
    pub async fn sweep_attachments(&self, before_ms: i64) -> Result<usize> {
        self.sweep_attachments_at(code_store::now_ms(), code_store::now_ms() - RECHECK_LINKED_MS, before_ms).await
    }

    /// [`Code::sweep_attachments`] as of `now_ms`, rechecking links looked for before `recheck_before_ms`.
    pub async fn sweep_attachments_at(&self, now_ms: i64, recheck_before_ms: i64, before_ms: i64) -> Result<usize> {
        let linked: Vec<(String, String)> = self.db.sql().query(
            "SELECT id, repo_id FROM attachments WHERE linked = 1 AND COALESCE(checked_ms, 0) < ? ORDER BY COALESCE(checked_ms, 0) LIMIT ?",
            params![recheck_before_ms, SWEEP_MAX],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )?;
        for (id, repo) in linked {
            if self.linked(&repo, &id)? {
                self.db.sql().execute("UPDATE attachments SET checked_ms = ? WHERE id = ?", params![now_ms, id])?;
            } else {
                self.db.sql().execute("UPDATE attachments SET linked = 0, unlinked_ms = ?, checked_ms = ? WHERE id = ? AND linked = 1", params![now_ms, now_ms, id])?;
            }
        }
        let due: Vec<(String, String)> = self.db.sql().query(
            "SELECT id, repo_id FROM attachments WHERE linked = 0 AND COALESCE(unlinked_ms, created_ms) < ? ORDER BY COALESCE(unlinked_ms, created_ms) LIMIT ?",
            params![before_ms, SWEEP_MAX],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )?;
        let mut gone = 0;
        for (id, repo) in due {
            if self.linked(&repo, &id)? {
                self.db.sql().execute("UPDATE attachments SET linked = 1, checked_ms = ? WHERE id = ?", params![now_ms, id])?;
                continue;
            }
            // The bytes first: a crash between leaves a row the next sweep takes again; one that
            // can't go now is tried again next time, and the rest still go.
            if let Err(e) = self.objects.delete(&format!("{}{id}", prefix(&repo))).await {
                tracing::warn!(picture = %id, error = %e, "sweeping a picture's bytes");
                continue;
            }
            self.db.sql().execute("DELETE FROM attachments WHERE id = ? AND linked = 0", params![id])?;
            gone += 1;
        }
        Ok(gone)
    }
}

fn too_large() -> Error {
    Error::Coded(413, "image_too_large", format!("a comment's picture is at most {} MiB", MAX_IMAGE >> 20))
}

#[cfg(test)]
mod tests {
    use super::image_type;

    #[test]
    fn pictures_are_told_by_their_bytes() {
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(image_type(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(image_type(b"GIF89a.."), Some("image/gif"));
        assert_eq!(image_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_type(b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>"), None);
        assert_eq!(image_type(b"RIFF"), None);
    }
}
