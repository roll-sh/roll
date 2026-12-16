//! Reactions (docs/code/http-api.md, "Reactions"; GitHub's): a person's 👍 and the rest on an
//! issue, a pull request, or a comment in their conversation. Anyone who reads the repo reacts;
//! each person has a reaction of a kind once on a thing. Every route names its change or issue, so
//! on a fleet it runs on the repo's owner (`cluster::classify`).

use crate::{Caller, Code, Error, Result};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use code_sql::params;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's reaction (`emoji`, one of GitHub's eight) on a change, an issue or a comment in one's
-- conversation (`subject_kind` 'change' | 'work' | 'comment'). `at` in unix milliseconds: a
-- thing's people in the order they reacted, a second apart or not.
CREATE TABLE IF NOT EXISTS reactions (
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    emoji TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (subject_kind, subject_id, owner_id, emoji)
);
CREATE INDEX IF NOT EXISTS reactions_repo ON reactions (repo_id);
"#;

/// GitHub's reactions, by their API names, in the order a picker shows them.
pub const EMOJI: [&str; 8] = ["+1", "-1", "laugh", "hooray", "confused", "heart", "rocket", "eyes"];
/// The people a summary names (the rest are a count).
const NAMES: usize = 10;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/changes/{id}/reactions", get(list_change))
        .route("/v1/code/changes/{id}/reactions/{emoji}", put(react_change).delete(unreact_change))
        .route("/v1/code/changes/{id}/comments/{cid}/reactions/{emoji}", put(react_change_comment).delete(unreact_change_comment))
        .route("/v1/code/work/{id}/reactions", get(list_work))
        .route("/v1/code/work/{id}/reactions/{emoji}", put(react_work).delete(unreact_work))
        .route("/v1/code/work/{id}/comments/{cid}/reactions/{emoji}", put(react_work_comment).delete(unreact_work_comment))
}

/// What a reaction is on: the change or issue (and its repo), or a comment of its conversation.
struct Target {
    repo: String,
    kind: &'static str,
    id: String,
}

/// The change or issue `id` as `caller` reads it, as `kind`'s conversation names it.
fn subject(code: &Code, caller: &Caller, kind: &'static str, id: &str) -> Result<(String, String)> {
    Ok(match kind {
        "change" => {
            let (r, c) = code.readable_change(caller, id)?;
            (r.id, c.id)
        }
        _ => {
            let (r, w) = code.readable_work(caller, id)?;
            (r.id, w.id)
        }
    })
}

/// The reaction's target: the subject itself, or comment `cid` of its conversation (a comment of
/// another subject is no comment of this one).
fn target(code: &Code, caller: &Caller, kind: &'static str, id: &str, cid: Option<&str>) -> Result<Target> {
    let (repo, sid) = subject(code, caller, kind, id)?;
    match cid {
        None => Ok(Target { repo, kind, id: sid }),
        Some(cid) => {
            let mut found: Vec<i64> = code.db.sql().query(
                "SELECT 1 FROM comments WHERE id = ? AND subject_kind = ? AND subject_id = ? AND tracking = 0",
                params![cid, kind, sid],
                |r| r.get(0),
            )?;
            // A pull request's comments on its lines (its threads') are its comments too.
            if found.is_empty() && kind == "change" {
                found = code.db.sql().query(
                    "SELECT 1 FROM review_comments rc JOIN review_threads t ON t.id = rc.thread_id WHERE rc.id = ? AND t.change_id = ? AND rc.deleted = 0",
                    params![cid, sid],
                    |r| r.get(0),
                )?;
            }
            if found.is_empty() {
                return Err(Error::NotFound(format!("comment {cid}")));
            }
            Ok(Target { repo, kind: "comment", id: cid.to_string() })
        }
    }
}

/// `PUT` (`on`) or `DELETE` a person's reaction: idempotent both ways.
fn set(code: &Code, caller: &Caller, t: Target, emoji: &str, on: bool) -> Result<StatusCode> {
    if !EMOJI.contains(&emoji) {
        return Err(Error::Invalid(format!("a reaction is one of {}", EMOJI.join(", "))));
    }
    let Some(me) = crate::inbox::person(code, caller)? else { return Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::REACTIONS.into())) };
    code.db.sql().write(|c| {
        if on {
            c.execute(
                "INSERT INTO reactions (subject_kind, subject_id, owner_id, emoji, repo_id, at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![t.kind, t.id, me, emoji, t.repo, code_store::now_ms()],
            )?;
        } else {
            c.execute("DELETE FROM reactions WHERE subject_kind = ? AND subject_id = ? AND owner_id = ? AND emoji = ?", params![t.kind, t.id, me, emoji])?;
        }
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Reactions on a thing, per emoji in [`EMOJI`]'s order: how many, whether the caller is one, and
/// the first [`NAMES`] people.
fn summaries(code: &Code, rows: &[(String, String)], me: Option<&str>, names: &mut HashMap<String, Option<String>>) -> Value {
    let mut by: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for (emoji, owner) in rows {
        if let Some(i) = EMOJI.iter().position(|e| e == emoji) {
            by.entry(i).or_default().push(owner);
        }
    }
    Value::Array(
        by.into_iter()
            .map(|(i, people)| {
                // Each person's name read once a page (`names`), however many things they reacted to.
                let shown: Vec<String> = people
                    .iter()
                    .take(NAMES)
                    .filter_map(|o| names.entry(o.to_string()).or_insert_with(|| code.db.owner_by_id(o).ok().flatten().map(|o| o.name)).clone())
                    .collect();
                json!({ "emoji": EMOJI[i], "count": people.len(), "mine": me.is_some_and(|m| people.contains(&m)), "people": shown })
            })
            .collect(),
    )
}

/// `GET …/reactions`: the subject's and its comments' (by comment id), for one page.
fn list(code: &Code, caller: &Caller, kind: &'static str, id: &str) -> Result<Json<Value>> {
    let (_, sid) = subject(code, caller, kind, id)?;
    let me = crate::inbox::person(code, caller)?;
    let own: Vec<(String, String)> =
        code.db.sql().query("SELECT emoji, owner_id FROM reactions WHERE subject_kind = ? AND subject_id = ? ORDER BY at, owner_id", params![kind, sid], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let on_comments: Vec<(String, String, String)> = code.db.sql().query(
        "SELECT r.subject_id, r.emoji, r.owner_id FROM reactions r JOIN comments c ON c.id = r.subject_id \
         WHERE r.subject_kind = 'comment' AND c.subject_kind = ? AND c.subject_id = ? ORDER BY r.at, r.owner_id",
        params![kind, sid],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    // And on its threads' comments (a pull request's comments on its lines).
    let on_lines: Vec<(String, String, String)> = if kind == "change" {
        code.db.sql().query(
            "SELECT r.subject_id, r.emoji, r.owner_id FROM reactions r JOIN review_comments rc ON rc.id = r.subject_id \
             JOIN review_threads t ON t.id = rc.thread_id WHERE r.subject_kind = 'comment' AND t.change_id = ? AND rc.deleted = 0 ORDER BY r.at, r.owner_id",
            [&sid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    } else {
        Vec::new()
    };
    let mut per: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (cid, emoji, owner) in on_comments.into_iter().chain(on_lines) {
        per.entry(cid).or_default().push((emoji, owner));
    }
    let mut names = HashMap::new();
    let comments: Map<String, Value> = per.into_iter().map(|(cid, rows)| (cid, summaries(code, &rows, me.as_deref(), &mut names))).collect();
    Ok(Json(json!({ "subject": summaries(code, &own, me.as_deref(), &mut names), "comments": comments })))
}

async fn list_change(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Value>> {
    list(&code, &caller, "change", &id)
}
async fn list_work(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Value>> {
    list(&code, &caller, "work", &id)
}
async fn react_change(State(code): S, caller: Caller, Path((id, emoji)): Path<(String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "change", &id, None)?, &emoji, true)
}
async fn unreact_change(State(code): S, caller: Caller, Path((id, emoji)): Path<(String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "change", &id, None)?, &emoji, false)
}
async fn react_change_comment(State(code): S, caller: Caller, Path((id, cid, emoji)): Path<(String, String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "change", &id, Some(&cid))?, &emoji, true)
}
async fn unreact_change_comment(State(code): S, caller: Caller, Path((id, cid, emoji)): Path<(String, String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "change", &id, Some(&cid))?, &emoji, false)
}
async fn react_work(State(code): S, caller: Caller, Path((id, emoji)): Path<(String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "work", &id, None)?, &emoji, true)
}
async fn unreact_work(State(code): S, caller: Caller, Path((id, emoji)): Path<(String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "work", &id, None)?, &emoji, false)
}
async fn react_work_comment(State(code): S, caller: Caller, Path((id, cid, emoji)): Path<(String, String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "work", &id, Some(&cid))?, &emoji, true)
}
async fn unreact_work_comment(State(code): S, caller: Caller, Path((id, cid, emoji)): Path<(String, String, String)>) -> Result<StatusCode> {
    set(&code, &caller, target(&code, &caller, "work", &id, Some(&cid))?, &emoji, false)
}
