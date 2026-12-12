//! A person's own work across repos (docs/code/http-api.md, "Your work"; GitHub's Pull requests and
//! Issues pages, Linear's My issues): the open pull requests they opened (`opened_by`) and the open
//! issues given to them (`assignee`), in every repo they read now. A repo they've left keeps its
//! rows, unseen, as the review requests do.

use crate::{Caller, Code, Result};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::params;
use serde_json::Value;
use std::sync::Arc;

type S = State<Arc<Code>>;

/// Most rows an answer has.
const MAX: usize = 100;
/// The rows looked through for the ones in repos the caller reads.
const SCAN: i64 = 500;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/me/changes", get(changes))
        .route("/v1/code/me/work", get(work))
}

/// `GET /v1/code/me/changes`: the caller's open pull requests, the most recently moved first.
async fn changes(State(code): S, caller: Caller) -> Result<Json<Vec<Value>>> {
    let Some(me) = crate::inbox::person(&code, &caller)? else { return Ok(Json(Vec::new())) };
    let ids: Vec<String> = code.db.sql().query(
        "SELECT id FROM changes WHERE opened_by = ? AND state IN ('open', 'queued', 'conflict') ORDER BY updated_at DESC LIMIT ?",
        params![me, SCAN],
        |r| r.get(0),
    )?;
    let mut out = Vec::new();
    for id in ids {
        if out.len() >= MAX {
            break;
        }
        let Ok((_, c)) = code.readable_change(&caller, &id) else { continue };
        out.push(serde_json::to_value(&c).unwrap_or_default());
    }
    Ok(Json(out))
}

/// `GET /v1/code/me/work`: the open issues given to the caller, the most recently moved first.
async fn work(State(code): S, caller: Caller) -> Result<Json<Vec<Value>>> {
    let Some(me) = crate::inbox::person(&code, &caller)? else { return Ok(Json(Vec::new())) };
    let ids: Vec<String> = code.db.sql().query(
        "SELECT id FROM work_items WHERE assignee = ? AND state IN ('open', 'claimed', 'review') ORDER BY updated_at DESC LIMIT ?",
        params![me, SCAN],
        |r| r.get(0),
    )?;
    let mut out = Vec::new();
    for id in ids {
        if out.len() >= MAX {
            break;
        }
        let Ok((_, w)) = code.readable_work(&caller, &id) else { continue };
        out.push(serde_json::to_value(code.work_view(w)?).unwrap_or_default());
    }
    Ok(Json(out))
}
