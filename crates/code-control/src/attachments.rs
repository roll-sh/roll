//! Images in comments (GitHub's paste, drop or pick into a comment box): a repo's own pictures,
//! uploaded by anyone who may comment on it and read by anyone who reads it. Each is one object
//! under the repo's prefix, never rewritten, and goes with the repo. Only pictures a browser shows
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

/// The largest picture (GitHub's is 10 MB).
pub const MAX_IMAGE: usize = 10 << 20;
/// What one person uploads in a day, every repo together.
pub const MAX_DAY_BYTES: i64 = 200 << 20;
/// What one repo holds, every picture together.
pub const MAX_REPO_BYTES: i64 = 2 << 30;
const MAX_NAME: usize = 200;
const DAY_MS: i64 = 86_400_000;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/repos/{owner}/{repo}/attachments", post(upload))
        .route("/v1/code/repos/{owner}/{repo}/attachments/{id}", get(download))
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
    uploader(&code, &caller, &r)?;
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
    let by = code.credit(&caller).map(|c| c.owner_id);
    let id = new_id("att");
    let size = bytes.len() as i64;
    let now = code_store::now_ms();
    // The quotas and the row in one write: two uploads at once can't both take the last room.
    code.db.sql().write(|c| {
        let held: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM attachments WHERE repo_id = ?", params![r.id], |x| x.get(0))?;
        if held + size > MAX_REPO_BYTES {
            return Err(Error::Coded(413, "repo_attachments_full", format!("a repo's pictures are at most {} GiB together", MAX_REPO_BYTES >> 30)));
        }
        if let Some(by) = &by {
            let today: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM attachments WHERE by_id = ? AND created_ms > ?", params![by, now - DAY_MS], |x| x.get(0))?;
            if today + size > MAX_DAY_BYTES {
                return Err(Error::Coded(413, "attachments_quota", format!("a person uploads at most {} MiB of pictures a day", MAX_DAY_BYTES >> 20)));
            }
        }
        c.execute(
            "INSERT INTO attachments (id, repo_id, by_id, name, content_type, size, sha256, created_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![id, r.id, by, name, content_type, size, sha256, now],
        )?;
        Ok(())
    })?;
    if let Err(e) = code.objects.put(&format!("{}{id}", prefix(&r.id)), bytes).await {
        // Not stored: its row goes too (a crash in between leaves a row that reads as missing).
        let _ = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM attachments WHERE id = ?", params![id])?));
        return Err(Error::Internal(e));
    }
    let url = format!("{}/v1/code/repos/{}/attachments/{id}", code.config.api_url.trim_end_matches('/'), r.full_name());
    // Brackets in the alt text would end it early.
    let alt: String = name.chars().filter(|c| !matches!(c, '[' | ']')).collect();
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "name": name, "content_type": content_type, "size": size, "url": url, "markdown": format!("![{alt}]({url})") })),
    ))
}

/// `GET /repos/{owner}/{repo}/attachments/{id}`: the picture, for whoever reads the repo. Served
/// as the image it is and nothing else: no sniffing, no script, kept privately (a CDN caches by
/// extension and keys on no cookie).
async fn download(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>, headers: axum::http::HeaderMap) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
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
/// author). Nobody signed in is a 401; the operator, an org's token or an app is nobody to post a
/// picture as (`not_a_person`, as rolld's gate answers first).
fn uploader(code: &Code, caller: &Caller, r: &crate::model::RepoRow) -> Result<()> {
    code.check_comment(caller, r)?;
    let person = match caller {
        Caller::Owner { id, .. } => caller.bot().is_some() || code.db.owner_by_id(id)?.is_some_and(|o| o.kind == crate::model::OwnerKind::User),
        _ => false,
    };
    if person { Ok(()) } else { Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::PICTURES.into())) }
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
