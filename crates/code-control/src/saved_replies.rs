//! Saved replies (GitHub's): a person's own canned comments, picked into any comment box. Theirs
//! alone, in their own session; nothing of a repo in them.

use crate::api::Body;
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's saved replies (`owner_id`, a user owner): a title to find it by and the text it
-- puts in a comment box. Times in unix seconds.
CREATE TABLE IF NOT EXISTS saved_replies (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS saved_replies_owner ON saved_replies (owner_id, title);
"#;

/// The most saved replies one person keeps (GitHub's: 100).
const MAX_PER_PERSON: i64 = 100;
const MAX_TITLE: usize = 100;
const MAX_BODY: usize = 10_000;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/me/saved-replies", get(list).post(create))
        .route("/v1/code/me/saved-replies/{id}", axum::routing::patch(update).delete(remove))
}

/// A person deleted: their saved replies go with them.
pub(crate) fn forget_person(c: &code_sql::Conn<'_>, owner_id: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM saved_replies WHERE owner_id = ?", [owner_id])?;
    Ok(())
}

/// The signed-in person, in their own session (`not_a_person` for any token).
fn me(code: &Code, caller: &Caller) -> Result<String> {
    if matches!(caller, Caller::Anonymous) {
        return Err(Error::Unauthorized);
    }
    let session = matches!(caller, Caller::Owner { token, bot: None, .. } if token == crate::SESSION_TOKEN_NAME);
    match crate::inbox::person(code, caller)? {
        Some(me) if session => Ok(me),
        _ => Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::SAVED_REPLIES.into())),
    }
}

fn checked(b: &Value, partial: bool) -> Result<(Option<String>, Option<String>)> {
    let title = match b.get("title") {
        None if partial => None,
        Some(Value::String(t)) if !t.trim().is_empty() && t.trim().chars().count() <= MAX_TITLE => Some(t.trim().to_string()),
        _ => return Err(Error::Invalid(format!("title is 1-{MAX_TITLE} characters"))),
    };
    let body = match b.get("body") {
        None if partial => None,
        Some(Value::String(t)) if !t.trim().is_empty() && t.chars().count() <= MAX_BODY => Some(t.clone()),
        _ => return Err(Error::Invalid(format!("body is 1-{MAX_BODY} characters"))),
    };
    Ok((title, body))
}

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Value> {
    Ok(json!({ "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "body": r.get::<_, String>(2)?, "created_at": r.get::<_, i64>(3)?, "updated_at": r.get::<_, i64>(4)? }))
}

const COLS: &str = "id, title, body, created_at, updated_at";

/// `GET /v1/code/me/saved-replies`: the person's saved replies, by title.
async fn list(State(code): S, caller: Caller) -> Result<Json<Vec<Value>>> {
    let me = me(&code, &caller)?;
    Ok(Json(code.db.sql().query(&format!("SELECT {COLS} FROM saved_replies WHERE owner_id = ? ORDER BY title, id"), [me.as_str()], row)?))
}

/// `POST /v1/code/me/saved-replies {title, body}` → 201: a new one (422 past 100).
async fn create(State(code): S, caller: Caller, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let me = me(&code, &caller)?;
    let (Some(title), Some(body)) = checked(&b, false)? else { unreachable!("checked answers both when not partial") };
    let id = new_id("sr");
    let t = crate::db::now();
    code.db.sql().write(|c| {
        let held: i64 = c.query_row("SELECT COUNT(*) FROM saved_replies WHERE owner_id = ?", [me.as_str()], |x| x.get(0))?;
        if held >= MAX_PER_PERSON {
            return Err(Error::Coded(422, "too_many_saved_replies", format!("one keeps at most {MAX_PER_PERSON} saved replies")));
        }
        c.execute("INSERT INTO saved_replies (id, owner_id, title, body, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)", params![id, me, title, body, t, t])?;
        Ok::<_, Error>(())
    })?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "title": title, "body": body, "created_at": t, "updated_at": t }))))
}

/// `PATCH /v1/code/me/saved-replies/{id} {title?, body?}`: the person's own (404 otherwise).
async fn update(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let me = me(&code, &caller)?;
    let (title, body) = checked(&b, true)?;
    let t = crate::db::now();
    let got = code.db.sql().write(|c| {
        let n = c.execute(
            "UPDATE saved_replies SET title = COALESCE(?, title), body = COALESCE(?, body), updated_at = ? WHERE id = ? AND owner_id = ?",
            params![title, body, t, id, me],
        )?;
        if n == 0 {
            return Ok::<_, Error>(None);
        }
        Ok(c.query_row(&format!("SELECT {COLS} FROM saved_replies WHERE id = ?"), [id.as_str()], row).optional()?)
    })?;
    got.map(Json).ok_or_else(|| Error::NotFound(format!("saved reply {id}")))
}

/// `DELETE /v1/code/me/saved-replies/{id}` → 204: the person's own (404 otherwise).
async fn remove(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let me = me(&code, &caller)?;
    let n = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM saved_replies WHERE id = ? AND owner_id = ?", params![id, me])?))?;
    if n == 0 {
        return Err(Error::NotFound(format!("saved reply {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}
