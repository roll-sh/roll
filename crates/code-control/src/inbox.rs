//! A person's inbox (docs/code/http-api.md, "Inbox"; GitHub's Notifications, Linear's Inbox): the
//! pull requests and issues where something happened that's theirs to see. One row per person per
//! subject, written in the same transaction as what caused it (a comment, an assignment), so a
//! crash never loses one and a closure that re-runs writes it once. The newest cause wins and
//! makes it unread again, as a GitHub notification thread does.
//!
//! A row names a repo, and the person may lose access to it later: every read keeps only the rows
//! whose repo the caller reads now, so a row never says anything its reader can't see.

use crate::bots::{bot_by_handle, mentions::mentions};
use crate::db::now;
use crate::model::{OwnerKind, RepoRow};
use crate::review::{Reviewer, ReviewerKind};
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{Conn, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's inbox: one row per person (`owner_id`, a user owner) per pull request or issue
-- (`subject_kind` 'change' or 'work'). `reason`: mention | reply | assigned, or a change's outcome
-- for whoever opened it: landed | closed | failed (`actor` 'roll'). `actor`: the owner or
-- bot whose act wrote it; `comment_id` the comment it was, if one. `updated_at` in unix
-- milliseconds (rows a second apart in the order they came, and an exact page cursor); `read_at` and
-- `done_at` in unix seconds.
CREATE TABLE IF NOT EXISTS inbox (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    actor TEXT NOT NULL,
    comment_id TEXT,
    updated_at INTEGER NOT NULL,
    read_at INTEGER,
    done_at INTEGER,
    UNIQUE (owner_id, subject_kind, subject_id)
);
CREATE INDEX IF NOT EXISTS inbox_owner ON inbox (owner_id, updated_at);
"#;

/// Most people one comment tells besides those it mentions (a long conversation's people).
const REPLY_MAX: usize = 100;
/// Most rows a list answers.
const LIST_MAX: usize = 100;
/// The rows a list or a count looks through for the ones in repos its caller reads.
const SCAN: usize = 1_000;
/// The most pages of [`SCAN`] rows a list reads to fill its answer.
const PAGES: usize = 5;
/// The ids one mark names.
const IDS_MAX: usize = 200;

/// A row's cause that a newer reply doesn't replace while it's unread: a mention, an issue given to
/// them or a failed check stays what the row says until it's read (GitHub keeps the stronger reason).
const KEEP: &str = "inbox.read_at IS NULL AND inbox.done_at IS NULL AND excluded.reason = 'reply' AND inbox.reason IN ('mention', 'assigned', 'failed')";

/// Writes (or brings back as unread) `to`'s row for a subject, inside the write that caused it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put(c: &Conn<'_>, to: &str, reason: &str, kind: &str, subject: &str, repo: &str, actor: &str, comment: Option<&str>) -> code_sql::Result<()> {
    let t = code_store::now_ms();
    c.execute(
        "INSERT INTO inbox (id, owner_id, subject_kind, subject_id, repo_id, reason, actor, comment_id, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (owner_id, subject_kind, subject_id) DO UPDATE SET \
         reason = CASE WHEN {KEEP} THEN inbox.reason ELSE excluded.reason END, \
         actor = CASE WHEN {KEEP} THEN inbox.actor ELSE excluded.actor END, \
         comment_id = CASE WHEN {KEEP} THEN inbox.comment_id ELSE excluded.comment_id END, \
         updated_at = excluded.updated_at, read_at = NULL, done_at = NULL"
            .replace("{KEEP}", KEEP)
            .as_str(),
        params![new_id("ibx"), to, kind, subject, repo, reason, actor, comment, t],
    )?;
    Ok(())
}

/// The people a comment's text @mentions, as owner ids: `@name` naming a person (never a bot of
/// the repo's owner, whose name it is first; `@owner/handle` is always a bot) who reads the repo
/// now, as an assignee must. Read before the comment's write. Anyone else gets no row: a stranger's
/// mentions in a repo they can't see would fill their inbox with rows they can't see or clear.
pub(crate) fn mentioned(code: &Code, r: &RepoRow, text: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for m in mentions(text) {
        if m.owner.is_some() || bot_by_handle(code.db.sql(), &r.owner_id, &m.handle)?.is_some() {
            continue;
        }
        if let Some(o) = code.db.owner(&m.handle)?
            && o.kind == OwnerKind::User
            && !out.contains(&o.id)
            && code.person_caller(&o.id)?.is_some_and(|c| Code::can_read(&c, r))
        {
            out.push(o.id);
        }
    }
    Ok(out)
}

/// Who a new comment on a subject tells, in the comment's own write: the people it mentions, then
/// whoever opened the issue or pull request, then everyone else in the conversation (the people
/// who commented, an issue's assignee). Never its author.
#[allow(clippy::too_many_arguments)]
pub(crate) fn comment(c: &Conn<'_>, kind: &str, subject: &str, repo: &str, author: &str, comment: &str, mentioned: &[String]) -> code_sql::Result<()> {
    let mut told: HashSet<&str> = HashSet::from([author]);
    for to in mentioned {
        if told.insert(to.as_str()) {
            put(c, to, "mention", kind, subject, repo, author, Some(comment))?;
        }
    }
    // Whoever opened it hears first (GitHub and Linear subscribe the author): its body isn't a comment.
    let table = if kind == "work" { "work_items" } else { "changes" };
    let opener: Option<String> = c.query(&format!("SELECT opened_by FROM {table} WHERE id = ?"), [subject], |r| r.get(0))?.into_iter().next().flatten();
    let mut people: Vec<String> = opener.into_iter().collect();
    people.extend(c.query(
        "SELECT author FROM comments WHERE subject_kind = ? AND subject_id = ? AND tracking = 0 GROUP BY author ORDER BY MAX(created_at) DESC",
        params![kind, subject],
        |r| r.get::<_, String>(0),
    )?);
    if kind == "work" {
        let assignee: Option<String> = c.query("SELECT assignee FROM work_items WHERE id = ?", [subject], |r| r.get(0))?.into_iter().next().flatten();
        people.extend(assignee);
    }
    let mut n = 0;
    for to in people.iter().filter(|p| p.starts_with("own_")) {
        if n >= REPLY_MAX {
            break;
        }
        if told.insert(to.as_str()) {
            put(c, to, "reply", kind, subject, repo, author, Some(comment))?;
            n += 1;
        }
    }
    Ok(())
}

/// How a change ended, for the person who opened it (`opened_by`): `landed`, `closed`, or
/// `failed` (a check turned to failure), by `by` (a person) or roll. Nobody's told who opened
/// nothing, and nobody of what they did themselves.
pub(crate) fn outcome(c: &Conn<'_>, change: &str, repo: &str, reason: &str, by: Option<&str>) -> code_sql::Result<()> {
    let to: Option<String> = c.query("SELECT opened_by FROM changes WHERE id = ?", [change], |r| r.get(0))?.into_iter().next().flatten();
    match to {
        Some(to) if to.starts_with("own_") && Some(to.as_str()) != by => put(c, &to, reason, "change", change, repo, by.unwrap_or("roll"), None),
        _ => Ok(()),
    }
}

/// Who a new comment on a pull request's diff tells, in its own write: the people it mentions
/// (`mentioned`, from [`mentioned`] before the write), then the thread's other people and whoever
/// opened the pull request. Its callers pass only roll's own comments: one synced from a host
/// (GitHub's) told its people there, and a sync of old ones mustn't flood anyone.
pub(crate) fn review_comment(c: &Conn<'_>, thread: &str, repo: &str, author: &Reviewer, comment: &str, mentioned: &[String]) -> code_sql::Result<()> {
    let Some(change) = c.query("SELECT change_id FROM review_threads WHERE id = ?", [thread], |r| r.get::<_, String>(0))?.into_iter().next() else { return Ok(()) };
    // The author as an owner (a person), or by its name for anyone else (an agent, a review app,
    // roll's reviewer): their comments on your pull request are news too, as GitHub's bots' are.
    let actor = match author.kind {
        ReviewerKind::User => c
            .query("SELECT id FROM owners WHERE name = ? AND kind = 'user'", [author.name.to_ascii_lowercase()], |r| r.get::<_, String>(0))?
            .into_iter()
            .next()
            .unwrap_or_else(|| author.name.clone()),
        _ => author.name.clone(),
    };
    let mut told: HashSet<String> = HashSet::from([actor.clone()]);
    for to in mentioned {
        if told.insert(to.clone()) {
            put(c, to, "mention", "change", &change, repo, &actor, Some(comment))?;
        }
    }
    let mut people: Vec<String> = c.query(
        "SELECT DISTINCT o.id FROM review_comments rc JOIN owners o ON o.name = rc.author_name AND o.kind = 'user' \
         WHERE rc.thread_id = ? AND rc.author_kind = 'user' AND rc.deleted = 0",
        [thread],
        |r| r.get(0),
    )?;
    people.extend(c.query("SELECT opened_by FROM changes WHERE id = ?", [change.as_str()], |r| r.get::<_, Option<String>>(0))?.into_iter().flatten());
    for to in people.iter().filter(|p| p.starts_with("own_")).take(REPLY_MAX) {
        if told.insert(to.clone()) {
            put(c, to, "reply", "change", &change, repo, &actor, Some(comment))?;
        }
    }
    Ok(())
}

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/inbox", get(list))
        .route("/v1/code/inbox/count", get(count))
        .route("/v1/code/inbox/read", post(read))
        .route("/v1/code/inbox/done", post(done))
}

/// The signed-in person's owner id, or none (an agent's or the operator's token has no inbox).
pub(crate) fn person(code: &Code, caller: &Caller) -> Result<Option<String>> {
    // `credit` is the one place a caller becomes a person or an agent (an automation's token, a
    // bot's): only a person has an inbox and opens a change as themselves.
    Ok(match code.credit(caller) {
        Some(crate::profile::Credit { owner_id, agent: false }) if caller.bot().is_none() && code.db.owner_by_id(&owner_id)?.is_some_and(|o| o.kind == OwnerKind::User) => Some(owner_id),
        _ => None,
    })
}

/// The repos `caller` reads among `ids`, each looked up once.
fn readable(code: &Code, caller: &Caller, ids: impl IntoIterator<Item = String>) -> Result<HashMap<String, RepoRow>> {
    let mut out = HashMap::new();
    let mut seen = HashSet::new();
    for id in ids {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(r) = code.db.repo_by_id(&id)?
            && Code::can_read(caller, &r)
        {
            out.insert(id, r);
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
struct ListQuery {
    /// Done rows too.
    all: Option<bool>,
    /// Only done rows (the list's Done view).
    done: Option<bool>,
    /// Rows updated before this `cursor` (the last row's on the page before): the next page.
    before: Option<i64>,
    /// The last row's `id` with `before`: rows of the same millisecond after it come next, never skipped.
    before_id: Option<String>,
    limit: Option<usize>,
}

struct Row {
    id: String,
    kind: String,
    subject: String,
    repo: String,
    reason: String,
    actor: String,
    comment: Option<String>,
    at: i64,
    read: bool,
    done: bool,
}

/// `GET /v1/code/inbox`: the caller's rows, newest first, in repos they read now.
async fn list(State(code): S, caller: Caller, Query(q): Query<ListQuery>) -> Result<Json<Vec<Value>>> {
    let Some(me) = person(&code, &caller)? else { return Ok(Json(Vec::new())) };
    let limit = q.limit.unwrap_or(50).clamp(1, LIST_MAX);
    let before = q.before.unwrap_or(i64::MAX);
    // `(updated_at, id)`: the order's own key, so rows sharing a millisecond are never skipped.
    let before_id = if q.before.is_some() { q.before_id.clone().unwrap_or_default() } else { String::new() };
    let which = if q.done.unwrap_or(false) {
        "AND done_at IS NOT NULL"
    } else if q.all.unwrap_or(false) {
        ""
    } else {
        "AND done_at IS NULL"
    };
    let sql = format!(
        "SELECT id, subject_kind, subject_id, repo_id, reason, actor, comment_id, updated_at, read_at, done_at FROM inbox \
         WHERE owner_id = ? AND (updated_at < ? OR (updated_at = ? AND id < ?)) {which} ORDER BY updated_at DESC, id DESC LIMIT ?"
    );
    // Pages of rows until the answer is full: rows in repos the caller can't read now (a repo they
    // left) are skipped, and must never hide the ones after them.
    let mut cursor = (before, before_id);
    let mut repos: HashMap<String, Option<RepoRow>> = HashMap::new();
    let mut out = Vec::new();
    for _ in 0..PAGES {
        let rows: Vec<Row> = code.db.sql().query(&sql, params![me, cursor.0, cursor.0, cursor.1, SCAN as i64], |r| {
            Ok(Row {
                id: r.get(0)?,
                kind: r.get(1)?,
                subject: r.get(2)?,
                repo: r.get(3)?,
                reason: r.get(4)?,
                actor: r.get(5)?,
                comment: r.get(6)?,
                at: r.get(7)?,
                read: r.get::<_, Option<i64>>(8)?.is_some(),
                done: r.get::<_, Option<i64>>(9)?.is_some(),
            })
        })?;
        let page = rows.len();
        if let Some(last) = rows.last() {
            cursor = (last.at, last.id.clone());
        }
        let fresh: Vec<String> = rows.iter().map(|r| r.repo.clone()).filter(|r| !repos.contains_key(r)).collect();
        let found = readable(&code, &caller, fresh.iter().cloned())?;
        for id in fresh {
            let r = found.get(&id).cloned();
            repos.insert(id, r);
        }
        for row in rows {
            if out.len() >= limit {
                break;
            }
            let Some(Some(r)) = repos.get(&row.repo) else { continue };
            let table = if row.kind == "work" { "work_items" } else { "changes" };
            let subject: Option<(i64, String, String)> = code
                .db
                .sql()
                .query(&format!("SELECT number, title, state FROM {table} WHERE id = ?"), [row.subject.as_str()], |s| Ok((s.get(0)?, s.get(1)?, s.get(2)?)))?
                .into_iter()
                .next();
            // A subject deleted since (a repo's issue removed): nothing to open.
            let Some((number, title, state)) = subject else { continue };
            out.push(json!({
                "id": row.id,
                "reason": row.reason,
                "read": row.read,
                "done": row.done,
                "updated_at": row.at / 1000,
                "cursor": row.at,
                "repo": r.full_name(),
                "subject": { "kind": row.kind, "id": row.subject, "number": number, "title": title, "state": state },
                "actor": crate::bots::comments::author_json(&code, &row.actor),
                "comment": row.comment,
            }));
        }
        if out.len() >= limit || page < SCAN {
            break;
        }
    }
    Ok(Json(out))
}

/// `GET /v1/code/inbox/count`: the caller's unread rows in repos they read now (the sidebar's count).
async fn count(State(code): S, caller: Caller) -> Result<Json<Value>> {
    let Some(me) = person(&code, &caller)? else { return Ok(Json(json!({ "unread": 0 }))) };
    let by_repo: Vec<(String, i64)> = code.db.sql().query(
        "SELECT repo_id, COUNT(*) FROM inbox WHERE owner_id = ? AND read_at IS NULL AND done_at IS NULL GROUP BY repo_id LIMIT ?",
        params![me, SCAN as i64],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let repos = readable(&code, &caller, by_repo.iter().map(|(r, _)| r.clone()))?;
    let unread: i64 = by_repo.iter().filter(|(r, _)| repos.contains_key(r)).map(|(_, n)| n).sum();
    Ok(Json(json!({ "unread": unread })))
}

#[derive(Deserialize)]
struct Mark {
    /// The rows to mark; none: every row of the caller's up to `upto`.
    ids: Option<Vec<String>>,
    /// Without `ids`: rows up to this `cursor` only (the newest the caller had seen), so rows that
    /// came after it aren't marked unseen.
    upto: Option<i64>,
}

/// `POST /v1/code/inbox/read`: rows read (they stay in the list).
async fn read(State(code): S, caller: Caller, Json(m): Json<Mark>) -> Result<StatusCode> {
    mark(&code, &caller, m, "UPDATE inbox SET read_at = ? WHERE owner_id = ? AND read_at IS NULL")
}

/// `POST /v1/code/inbox/done`: rows done (out of the list until something new happens there).
async fn done(State(code): S, caller: Caller, Json(m): Json<Mark>) -> Result<StatusCode> {
    mark(&code, &caller, m, "UPDATE inbox SET done_at = ?, read_at = COALESCE(read_at, ?) WHERE owner_id = ? AND done_at IS NULL")
}

/// One of the marks over the caller's own rows: `sql` takes the time (twice for done), the owner,
/// and gets `AND id = ?` for each id named. Ids that aren't the caller's change nothing.
fn mark(code: &Code, caller: &Caller, m: Mark, sql: &str) -> Result<StatusCode> {
    let Some(me) = person(code, caller)? else { return Err(Error::Forbidden("an inbox is a signed-in person's".into())) };
    if m.ids.as_ref().is_some_and(|ids| ids.len() > IDS_MAX) {
        return Err(Error::Invalid(format!("at most {IDS_MAX} ids at once")));
    }
    let twice = sql.contains("COALESCE");
    let upto = m.upto.unwrap_or(i64::MAX);
    code.db.sql().write(|c| {
        let t = now();
        let run = |id: Option<&str>| -> code_sql::Result<usize> {
            match (twice, id) {
                (false, None) => c.execute(&format!("{sql} AND updated_at <= ?"), params![t, me, upto]),
                (true, None) => c.execute(&format!("{sql} AND updated_at <= ?"), params![t, t, me, upto]),
                (false, Some(id)) => c.execute(&format!("{sql} AND id = ?"), params![t, me, id]),
                (true, Some(id)) => c.execute(&format!("{sql} AND id = ?"), params![t, t, me, id]),
            }
        };
        match &m.ids {
            None => {
                run(None)?;
            }
            Some(ids) => {
                for id in ids {
                    run(Some(id))?;
                }
            }
        }
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}
