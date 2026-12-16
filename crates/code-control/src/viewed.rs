//! A person's Viewed marks on a pull request's files (GitHub's "Viewed"), kept with roll so they
//! follow the person to another browser or machine: each file's path and the fingerprint of the
//! diff it was viewed at (the dashboard's, `lib/diff-viewed.ts`: a file a new revision touches
//! again reads "changed since you viewed"). The fingerprint is opaque here.

use crate::api::{Body as B, Q};
use crate::{Caller, Code, Error, Result};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::params;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's Viewed files on a change: path → the fingerprint of the diff they viewed it at.
CREATE TABLE IF NOT EXISTS viewed_files (
    owner_id TEXT NOT NULL,
    change_id TEXT NOT NULL,
    path TEXT NOT NULL,
    print TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, change_id, path)
);
"#;

/// Files a person marks on one change at most (a diff here holds no more than a few thousand).
const MAX_FILES: i64 = 5000;
const MAX_PATH: usize = 4096;
const MAX_PRINT: usize = 64;

pub fn routes() -> Router<Arc<Code>> {
    Router::new().route("/v1/code/changes/{id}/viewed", get(list).put(mark).delete(unmark))
}

/// The change `id` as `caller` reads it, and the person they are (none for an agent's or the
/// operator's token: their marks stay in the browser).
fn whose(code: &Code, caller: &Caller, id: &str) -> Result<(String, Option<String>)> {
    let (_, c) = code.readable_change(caller, id)?;
    Ok((c.id, crate::inbox::person(code, caller)?))
}

/// `{path: print}`: what this person marked Viewed on the change; none for anyone else.
async fn list(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Value>> {
    let (cid, me) = whose(&code, &caller, &id)?;
    let Some(me) = me else { return Ok(Json(Value::Object(Map::new()))) };
    let rows: Vec<(String, String)> = code.db.sql().query(
        "SELECT path, print FROM viewed_files WHERE owner_id = ? AND change_id = ? ORDER BY path",
        params![me, cid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(Json(Value::Object(rows.into_iter().map(|(p, f)| (p, Value::String(f))).collect())))
}

/// Mark a file Viewed at a fingerprint (again: the newer one).
async fn mark(State(code): S, caller: Caller, Path(id): Path<String>, B(b): B) -> Result<StatusCode> {
    let (cid, me) = whose(&code, &caller, &id)?;
    let Some(me) = me else { return Err(Error::Forbidden("Viewed marks are a signed-in person's".into())) };
    let path = b.get("path").and_then(Value::as_str).filter(|p| !p.is_empty() && p.len() <= MAX_PATH).ok_or_else(|| Error::Invalid(format!("path: 1-{MAX_PATH} bytes")))?;
    let print = b
        .get("print")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty() && f.len() <= MAX_PRINT && f.bytes().all(|c| c.is_ascii_alphanumeric()))
        .ok_or_else(|| Error::Invalid(format!("print: 1-{MAX_PRINT} letters and digits")))?;
    code.db.sql().write(|c| {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM viewed_files WHERE owner_id = ? AND change_id = ?", params![me, cid], |r| r.get(0))?;
        let had: i64 = c.query_row("SELECT COUNT(*) FROM viewed_files WHERE owner_id = ? AND change_id = ? AND path = ?", params![me, cid, path], |r| r.get(0))?;
        if had == 0 && n >= MAX_FILES {
            return Err(Error::Invalid(format!("at most {MAX_FILES} files are marked on a pull request")));
        }
        c.execute(
            "INSERT INTO viewed_files (owner_id, change_id, path, print, at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (owner_id, change_id, path) DO UPDATE SET print = excluded.print, at = excluded.at",
            params![me, cid, path, print, crate::db::now()],
        )?;
        Ok(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Unmark {
    path: String,
}

/// Mark a file not Viewed (whether it was or not).
async fn unmark(State(code): S, caller: Caller, Path(id): Path<String>, Q(q): Q<Unmark>) -> Result<StatusCode> {
    let (cid, me) = whose(&code, &caller, &id)?;
    let Some(me) = me else { return Err(Error::Forbidden("Viewed marks are a signed-in person's".into())) };
    code.db.sql().execute("DELETE FROM viewed_files WHERE owner_id = ? AND change_id = ? AND path = ?", params![me, cid, q.path])?;
    Ok(StatusCode::NO_CONTENT)
}
