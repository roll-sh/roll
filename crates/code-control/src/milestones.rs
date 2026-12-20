//! Milestones (docs/code/http-api.md, "Milestones"; GitHub's): a repo's named goals, each with an
//! optional due date, that issues and pull requests are put in. Each shows how far along it is.
//! Anyone who reads the repo reads them. Its writers make, change, close and delete them, and put
//! items in them. Deleting one takes it off its items. Every route names the repo, so on a fleet it
//! runs on the repo's owner (`cluster::classify`).

use crate::api::Body;
use crate::model::{MilestoneRef, RepoRow};
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A repo's milestone. `number` counts up in the repo (never reused: `milestone_numbers`);
-- `title_key` is the title in lower case (one title per repo, any case). `due_on` is a day
-- (YYYY-MM-DD) or none. `state`: 'open' or 'closed'. Times in unix seconds. Issues and pull
-- requests name one by its id (`work_items.milestone`, `changes.milestone`).
CREATE TABLE IF NOT EXISTS milestones (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    title_key TEXT NOT NULL,
    description TEXT NOT NULL,
    due_on TEXT,
    state TEXT NOT NULL,
    created_by TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    closed_at INTEGER,
    UNIQUE (repo_id, number),
    UNIQUE (repo_id, title_key)
);
-- The last milestone number a repo gave out: a deleted one's number isn't given again.
CREATE TABLE IF NOT EXISTS milestone_numbers (
    repo_id TEXT PRIMARY KEY,
    last INTEGER NOT NULL
);
"#;

/// Most milestones a repo holds (open and closed).
const MAX_MILESTONES: i64 = 500;
/// A title, at most (GitHub's).
const MAX_TITLE: usize = 255;
/// A description, at most.
const MAX_DESCRIPTION: usize = 10_000;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/repos/{owner}/{repo}/milestones", get(list).post(create))
        .route("/v1/code/repos/{owner}/{repo}/milestones/{number}", get(one).patch(update).delete(remove))
}

/// A row's `(number, title)` as the change and work-item reads take them.
pub(crate) fn of_row(number: Option<i64>, title: Option<String>) -> Option<MilestoneRef> {
    Some(MilestoneRef { number: number?, title: title? })
}

struct Row {
    id: String,
    number: i64,
    title: String,
    description: String,
    due_on: Option<String>,
    state: String,
    created_at: i64,
    updated_at: i64,
    closed_at: Option<i64>,
}

const COLS: &str = "id, number, title, description, due_on, state, created_at, updated_at, closed_at";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        number: r.get(1)?,
        title: r.get(2)?,
        description: r.get(3)?,
        due_on: r.get(4)?,
        state: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        closed_at: r.get(8)?,
    })
}

/// How many of a milestone's issues and pull requests are open and how many finished (done or
/// closed issues; landed or closed pull requests).
#[derive(Default, Clone, Copy)]
struct Counts {
    open_issues: i64,
    closed_issues: i64,
    open_changes: i64,
    closed_changes: i64,
}

/// Every milestone's counts in the repo, by its id: one grouped read of each table.
fn counts(code: &Code, repo: &str, only: Option<&str>) -> Result<HashMap<String, Counts>> {
    let mut out: HashMap<String, Counts> = HashMap::new();
    for table in ["work_items", "changes"] {
        let rows: Vec<(String, String, i64)> = code.db.sql().query(
            &format!("SELECT milestone, state, COUNT(*) FROM {table} WHERE repo_id = ? AND milestone IS NOT NULL AND (CAST(? AS TEXT) IS NULL OR milestone = ?) GROUP BY milestone, state"),
            params![repo, only, only],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        for (id, state, n) in rows {
            let c = out.entry(id).or_default();
            let finished = matches!(state.as_str(), "done" | "closed" | "landed");
            match (table, finished) {
                ("work_items", false) => c.open_issues += n,
                ("work_items", true) => c.closed_issues += n,
                (_, false) => c.open_changes += n,
                (_, true) => c.closed_changes += n,
            }
        }
    }
    Ok(out)
}

fn view(x: &Row, c: Counts) -> Value {
    json!({
        "number": x.number,
        "title": x.title,
        "description": x.description,
        "due_on": x.due_on,
        "state": x.state,
        "open_issues": c.open_issues,
        "closed_issues": c.closed_issues,
        "open_changes": c.open_changes,
        "closed_changes": c.closed_changes,
        "created_at": x.created_at,
        "updated_at": x.updated_at,
        "closed_at": x.closed_at,
    })
}

fn by_number(c: &code_sql::Conn<'_>, repo: &str, number: i64) -> code_sql::Result<Option<Row>> {
    c.query_row(&format!("SELECT {COLS} FROM milestones WHERE repo_id = ? AND number = ?"), params![repo, number], row).optional()
}

fn number_of(s: &str) -> Result<i64> {
    s.trim_start_matches('#').parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(|| Error::NotFound(format!("milestone {s}")))
}

fn shown(code: &Code, repo: &str, number: i64) -> Result<Value> {
    let x = code.db.sql().read(|c| by_number(c, repo, number))?.ok_or_else(|| Error::NotFound(format!("milestone {number}")))?;
    let c = counts(code, repo, Some(&x.id))?.remove(&x.id).unwrap_or_default();
    Ok(view(&x, c))
}

#[derive(Deserialize)]
struct ListQuery {
    /// `open` (the default), `closed` or `all`.
    state: Option<String>,
}

/// `GET /milestones?state=`: open ones by due date (the soonest first, undated last), closed
/// ones the most recently closed first; `all`: open, then closed.
async fn list(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Query(q): Query<ListQuery>) -> Result<Json<Vec<Value>>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let states: &[&str] = match q.state.as_deref().unwrap_or("open") {
        "open" => &["open"],
        "closed" => &["closed"],
        "all" => &["open", "closed"],
        s => return Err(Error::Invalid(format!("state is open, closed or all, not {s:?}"))),
    };
    let counts = counts(&code, &r.id, None)?;
    let mut out = Vec::new();
    for state in states {
        let order = if *state == "open" { "CASE WHEN due_on IS NULL THEN 1 ELSE 0 END, due_on, number" } else { "closed_at DESC, number DESC" };
        let rows: Vec<Row> = code.db.sql().query(&format!("SELECT {COLS} FROM milestones WHERE repo_id = ? AND state = ? ORDER BY {order}"), params![r.id, state], row)?;
        out.extend(rows.iter().map(|x| view(x, counts.get(&x.id).copied().unwrap_or_default())));
    }
    Ok(Json(out))
}

/// `GET /milestones/{number}`.
async fn one(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(shown(&code, &r.id, number_of(&number)?)?))
}

/// A body read once the caller may write (a denial before a malformed body).
fn parsed<T: serde::de::DeserializeOwned>(b: Value) -> Result<T> {
    serde_json::from_value(b).map_err(|e| Error::Invalid(e.to_string()))
}

fn check_title(t: &str) -> Result<String> {
    let t = t.trim();
    if t.is_empty() {
        return Err(Error::Invalid("a milestone needs a title".into()));
    }
    if t.chars().count() > MAX_TITLE {
        return Err(Error::Invalid(format!("a milestone's title is at most {MAX_TITLE} characters")));
    }
    Ok(t.to_string())
}

fn check_description(d: &str) -> Result<()> {
    if d.chars().count() > MAX_DESCRIPTION {
        return Err(Error::Invalid(format!("a milestone's description is at most {MAX_DESCRIPTION} characters")));
    }
    Ok(())
}

/// A due date as kept: a real day, `YYYY-MM-DD` (a time after it, as GitHub's API sends one, is
/// dropped).
fn check_due(d: &str) -> Result<String> {
    let day = d.trim().get(..10).unwrap_or(d.trim());
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let ok = day.len() == 10
        && digits(&day[..4])
        && digits(&day[5..7])
        && digits(&day[8..])
        && day.as_bytes()[4] == b'-'
        && day.as_bytes()[7] == b'-'
        && match (day[..4].parse::<i32>(), day[5..7].parse::<u32>(), day[8..].parse::<u32>()) {
            (Ok(y), Ok(m), Ok(dd)) => (1..=12).contains(&m) && dd >= 1 && dd <= days_in(y, m) && (1970..=9999).contains(&y),
            _ => false,
        };
    if !ok {
        return Err(Error::Invalid(format!("due_on is a day, YYYY-MM-DD, not {d:?}")));
    }
    Ok(day.to_string())
}

fn days_in(y: i32, m: u32) -> u32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn title_taken(title: &str) -> Error {
    Error::Coded(409, "milestone_exists", format!("the repo has a milestone called {title:?}"))
}

#[derive(Deserialize)]
struct New {
    title: String,
    #[serde(default)]
    description: String,
    due_on: Option<String>,
}

/// `POST /milestones {title, description?, due_on?}` → 201: an open milestone, numbered next.
async fn create(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    let n: New = parsed(b)?;
    let title = check_title(&n.title)?;
    check_description(&n.description)?;
    let due = n.due_on.as_deref().filter(|d| !d.trim().is_empty()).map(check_due).transpose()?;
    let by = code.credit(&caller).map(|c| c.owner_id);
    let now = crate::db::now();
    let number = code.db.sql().write(|c| {
        let held: i64 = c.query_row("SELECT COUNT(*) FROM milestones WHERE repo_id = ?", params![r.id], |x| x.get(0))?;
        if held >= MAX_MILESTONES {
            return Err(Error::Coded(422, "too_many_milestones", format!("a repo holds at most {MAX_MILESTONES} milestones")));
        }
        // Checked first: a failed insert would end a Postgres transaction.
        if c.query_row("SELECT 1 FROM milestones WHERE repo_id = ? AND title_key = ?", params![r.id, title.to_lowercase()], |x| x.get::<_, i64>(0)).optional()?.is_some() {
            return Err(title_taken(&title));
        }
        let last: i64 = c.query_row("SELECT COALESCE(MAX(last), 0) FROM milestone_numbers WHERE repo_id = ?", params![r.id], |x| x.get(0))?;
        let number = last + 1;
        c.execute(
            "INSERT INTO milestone_numbers (repo_id, last) VALUES (?, ?) ON CONFLICT (repo_id) DO UPDATE SET last = excluded.last",
            params![r.id, number],
        )?;
        c.execute(
            &format!("INSERT INTO milestones (repo_id, title_key, created_by, {COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'open', ?, ?, NULL)"),
            params![r.id, title.to_lowercase(), by, new_id("ms"), number, title, n.description, due, now, now],
        )?;
        Ok::<_, Error>(number)
    })?;
    Ok((StatusCode::CREATED, Json(shown(&code, &r.id, number)?)))
}

#[derive(Deserialize)]
struct Patch {
    title: Option<String>,
    description: Option<String>,
    /// A day, or null (or "") for none.
    #[serde(default, deserialize_with = "double_option")]
    due_on: Option<Option<String>>,
    state: Option<String>,
}

/// Tells a field set to null from one left out.
fn double_option<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

/// `PATCH /milestones/{number} {title?, description?, due_on?, state?}`: read and written in
/// one transaction, so two edits never undo each other.
async fn update(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    let number = number_of(&number)?;
    let p: Patch = parsed(b)?;
    let title = p.title.as_deref().map(check_title).transpose()?;
    if let Some(d) = &p.description {
        check_description(d)?;
    }
    let due = match &p.due_on {
        None => None,
        Some(d) => Some(d.as_deref().filter(|d| !d.trim().is_empty()).map(check_due).transpose()?),
    };
    let state = match p.state.as_deref() {
        None => None,
        Some(s @ ("open" | "closed")) => Some(s),
        Some(s) => return Err(Error::Invalid(format!("state is open or closed, not {s:?}"))),
    };
    let now = crate::db::now();
    code.db.sql().write(|c| {
        let mut x = by_number(c, &r.id, number)?.ok_or_else(|| Error::NotFound(format!("milestone {number}")))?;
        if let Some(t) = &title {
            if t.to_lowercase() != x.title.to_lowercase()
                && c.query_row("SELECT 1 FROM milestones WHERE repo_id = ? AND title_key = ?", params![r.id, t.to_lowercase()], |x| x.get::<_, i64>(0)).optional()?.is_some()
            {
                return Err(title_taken(t));
            }
            x.title = t.clone();
        }
        if let Some(d) = &p.description {
            x.description = d.clone();
        }
        if let Some(d) = &due {
            x.due_on = d.clone();
        }
        if let Some(s) = state
            && s != x.state
        {
            x.closed_at = (s == "closed").then_some(now);
            x.state = s.to_string();
        }
        c.execute(
            "UPDATE milestones SET title = ?, title_key = ?, description = ?, due_on = ?, state = ?, closed_at = ?, updated_at = ? WHERE id = ?",
            params![x.title, x.title.to_lowercase(), x.description, x.due_on, x.state, x.closed_at, now, x.id],
        )?;
        Ok::<_, Error>(())
    })?;
    Ok(Json(shown(&code, &r.id, number)?))
}

/// `DELETE /milestones/{number}` → 204: it goes, and its issues and pull requests are in none.
async fn remove(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    let number = number_of(&number)?;
    code.db.sql().write(|c| {
        let x = by_number(c, &r.id, number)?.ok_or_else(|| Error::NotFound(format!("milestone {number}")))?;
        c.execute("UPDATE work_items SET milestone = NULL WHERE repo_id = ? AND milestone = ?", params![r.id, x.id])?;
        c.execute("UPDATE changes SET milestone = NULL WHERE repo_id = ? AND milestone = ?", params![r.id, x.id])?;
        c.execute("DELETE FROM milestones WHERE id = ?", params![x.id])?;
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// A repo deleted: its milestones go with it.
pub(crate) fn forget_repo(c: &code_sql::Conn<'_>, repo: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM milestones WHERE repo_id = ?", params![repo])?;
    c.execute("DELETE FROM milestone_numbers WHERE repo_id = ?", params![repo])?;
    Ok(())
}

/// Which milestone a list narrows to (`?milestone=`): a number, `none` (in none) or `*` (in one).
#[derive(Clone, Copy)]
pub enum Narrow {
    Number(i64),
    None,
    Any,
}

impl Narrow {
    pub fn parse(s: Option<&str>) -> Result<Option<Narrow>> {
        match s.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(None),
            Some(s) if s.eq_ignore_ascii_case("none") => Ok(Some(Narrow::None)),
            Some("*") => Ok(Some(Narrow::Any)),
            Some(s) => s.trim_start_matches('#').parse::<i64>().map(|n| Some(Narrow::Number(n))).map_err(|_| Error::Invalid("milestone is a number, none or *".into())),
        }
    }

    /// The clause for a list of `table`'s rows (its `repo_id` and `milestone` columns).
    pub(crate) fn push(self, table: &str, sql: &mut String, args: &mut Vec<code_sql::Value>) {
        match self {
            Narrow::None => sql.push_str(" AND milestone IS NULL"),
            Narrow::Any => sql.push_str(" AND milestone IS NOT NULL"),
            Narrow::Number(n) => {
                sql.push_str(&format!(" AND milestone IN (SELECT id FROM milestones WHERE milestones.repo_id = {table}.repo_id AND number = ?)"));
                args.push(code_sql::Value::Int(n));
            }
        }
    }
}

/// An issue's or a pull request's `milestone` from a `PATCH` body: a number of one of the repo's
/// milestones (open or closed), or null for none. Writers only. A pull request's timeline says
/// so (`milestoned`, `demilestoned`). Returns whether it moved.
pub(crate) fn set_on(code: &Code, r: &RepoRow, kind: Subject<'_>, v: &Value, by: Option<&str>) -> Result<bool> {
    let to = match v {
        Value::Null => None,
        v => Some(v.as_i64().filter(|n| *n > 0).ok_or_else(|| Error::Invalid("milestone is a milestone's number, or null".into()))?),
    };
    let (table, id) = match kind {
        Subject::Change(id) => ("changes", id),
        Subject::Work(id) => ("work_items", id),
    };
    // The milestone and the item's current one read where they're written: one deleted meanwhile
    // is never put on an item.
    let moved = code.db.sql().write(|c| {
        let to = match to {
            Some(n) => Some(by_number(c, &r.id, n)?.ok_or_else(|| Error::Invalid(format!("there's no milestone {n} in {}", r.full_name())))?),
            None => None,
        };
        let was: Option<(String, String)> = c
            .query_row(&format!("SELECT m.id, m.title FROM {table} t JOIN milestones m ON m.id = t.milestone WHERE t.id = ?"), params![id], |x| Ok((x.get(0)?, x.get(1)?)))
            .optional()?;
        if was.as_ref().map(|w| &w.0) == to.as_ref().map(|x| &x.id) {
            return Ok::<_, Error>(None);
        }
        c.execute(&format!("UPDATE {table} SET milestone = ?, updated_at = ? WHERE id = ?"), params![to.as_ref().map(|x| &x.id), crate::db::now(), id])?;
        Ok(Some((was.map(|w| w.1), to.map(|x| x.title))))
    })?;
    let Some((was, now)) = moved else { return Ok(false) };
    if let Subject::Change(id) = kind {
        let mut events = Vec::new();
        if let Some(title) = was {
            events.push(("demilestoned", json!({ "milestone": title })));
        }
        if let Some(title) = now {
            events.push(("milestoned", json!({ "milestone": title })));
        }
        code.db.add_change_events(id, &events, by)?;
    }
    Ok(true)
}

/// A `milestone` a `PATCH` body names, checked before anything of the item is written: a number of
/// one of `r`'s milestones, or null.
pub(crate) fn check(code: &Code, r: &RepoRow, v: &Value) -> Result<()> {
    if v.is_null() {
        return Ok(());
    }
    let n = v.as_i64().filter(|n| *n > 0).ok_or_else(|| Error::Invalid("milestone is a milestone's number, or null".into()))?;
    code.db.sql().read(|c| by_number(c, &r.id, n))?.ok_or_else(|| Error::Invalid(format!("there's no milestone {n} in {}", r.full_name())))?;
    Ok(())
}

/// What [`set_on`] puts in a milestone.
#[derive(Clone, Copy)]
pub(crate) enum Subject<'a> {
    Change(&'a str),
    Work(&'a str),
}
