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
CREATE INDEX IF NOT EXISTS inbox_owner_repo ON inbox (owner_id, repo_id);
-- The pull requests and issues a person muted (GitHub's Unsubscribe): only a mention of them
-- writes their row there now. `at` in unix seconds.
CREATE TABLE IF NOT EXISTS inbox_mutes (
    owner_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, subject_kind, subject_id)
);
-- The pull requests and issues a person subscribed to without taking part (GitHub's Subscribe):
-- every comment there, and a pull request landing or closing, writes their row. `at` in unix
-- seconds.
-- A person watching a repo (GitHub's Watch): `all` (every pull request and issue opened, comment,
-- landing and close there writes their row, `subscribed`) or `ignore` (only a mention of them).
-- No row: participating. `at` in unix seconds.
CREATE TABLE IF NOT EXISTS repo_watches (
    repo_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    level TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, owner_id)
);
CREATE INDEX IF NOT EXISTS repo_watches_level ON repo_watches (repo_id, level);
-- What a repo's watchers are still to hear (`fan_out_watchers`): recorded in the write that caused
-- it, then each watcher (`level = 'all'`) who reads the repo then gets their row, a page at a
-- time, past the cursor (`cursor_at`, `cursor_owner`: the last watcher reached, in `repo_watches`
-- order), never those in `told` (a JSON list: who the write told already). `created_ms` unix ms.
CREATE TABLE IF NOT EXISTS inbox_fanout (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    comment_id TEXT,
    told TEXT NOT NULL,
    cursor_at INTEGER,
    cursor_owner TEXT,
    created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS inbox_follows (
    owner_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (subject_kind, subject_id, owner_id)
);
"#;

/// The reasons a row is written for, the list's `reason` filter's words.
const REASONS: [&str; 11] = ["mention", "reply", "assigned", "review_requested", "reviewed", "released", "subscribed", "landed", "closed", "failed", "auto_land"];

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

/// A row's cause that a newer reply or watcher's news doesn't replace while it's unread: a mention,
/// something given to them or a failed check stays what the row says until it's read (GitHub keeps
/// the stronger reason).
const KEEP: &str = "inbox.read_at IS NULL AND inbox.done_at IS NULL AND excluded.reason IN ('reply', 'subscribed') AND inbox.reason IN ('mention', 'assigned', 'review_requested', 'failed')";

/// Writes (or brings back as unread) `to`'s row for a subject, inside the write that caused it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put(c: &Conn<'_>, to: &str, reason: &str, kind: &str, subject: &str, repo: &str, actor: &str, comment: Option<&str>) -> code_sql::Result<()> {
    // Muted: only a mention still reaches them (GitHub's: unsubscribed, but you were named).
    if reason != "mention" && !c.query("SELECT 1 FROM inbox_mutes WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![to, kind, subject], |r| r.get::<_, i64>(0))?.is_empty() {
        return Ok(());
    }
    // The repo ignored: what's asked of them by name still reaches them (a mention, an assignment,
    // a review request), and so does what they subscribed to themselves.
    if !matches!(reason, "mention" | "assigned" | "review_requested")
        && !c.query("SELECT 1 FROM repo_watches WHERE repo_id = ? AND owner_id = ? AND level = 'ignore'", params![repo, to], |r| r.get::<_, i64>(0))?.is_empty()
        && c.query("SELECT 1 FROM inbox_follows WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![to, kind, subject], |r| r.get::<_, i64>(0))?.is_empty()
    {
        return Ok(());
    }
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
    // Their email too, as their setting chooses (in this write: a row never misses its mail).
    crate::mail::queue(c, to, reason, kind, subject, repo, actor, comment)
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
        if let Some(id) = reader(code, r, &m.handle)?
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// The person `name` is, as their owner id, when they read the repo now: whom a mention or a review
/// request tells (anyone else would get a row they can't open or clear).
pub(crate) fn reader(code: &Code, r: &RepoRow, name: &str) -> Result<Option<String>> {
    Ok(match code.db.owner(name)? {
        Some(o) if o.kind == OwnerKind::User && code.person_caller(&o.id)?.is_some_and(|c| Code::can_read(&c, r)) => Some(o.id),
        _ => None,
    })
}

/// Who a new comment on a subject tells, in the comment's own write: the people it mentions, then
/// whoever opened the issue or pull request, then everyone else in the conversation (the people
/// who commented, its assignee), then those subscribed to it. Never its author.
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
    people.extend(c.query(&format!("SELECT assignee FROM {table} WHERE id = ?"), [subject], |r| r.get::<_, Option<String>>(0))?.into_iter().flatten());
    people.extend(followers(c, kind, subject)?);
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
    // Those watching the repo for all its activity, who haven't heard yet: every one of them,
    // after this write (`fan_out_watchers`).
    queue_watchers(c, kind, subject, repo, author, Some(comment), told.iter().copied())
}

/// How a change ended, for the person who opened it (`opened_by`): `landed`, `closed`, or
/// `failed` (a check turned to failure), by `by` (a person) or roll. Nobody's told who opened
/// nothing, and nobody of what they did themselves.
pub(crate) fn outcome(c: &Conn<'_>, change: &str, repo: &str, reason: &str, by: Option<&str>) -> code_sql::Result<()> {
    let to: Option<String> = c.query("SELECT opened_by FROM changes WHERE id = ?", [change], |r| r.get(0))?.into_iter().next().flatten();
    if let Some(to) = &to
        && to.starts_with("own_")
        && Some(to.as_str()) != by
    {
        put(c, to, reason, "change", change, repo, by.unwrap_or("roll"), None)?;
    }
    // Its assignee and those subscribed hear it landed or closed (`subscribed`: the row's state
    // says which).
    if matches!(reason, "landed" | "closed") {
        let mut told: HashSet<String> = to.iter().cloned().chain(by.map(str::to_string)).collect();
        let assignee: Vec<String> = c.query("SELECT assignee FROM changes WHERE id = ?", [change], |r| r.get::<_, Option<String>>(0))?.into_iter().flatten().collect();
        for f in assignee.into_iter().chain(followers(c, "change", change)?.into_iter().take(REPLY_MAX)) {
            if told.insert(f.clone()) {
                put(c, &f, "subscribed", "change", change, repo, by.unwrap_or("roll"), None)?;
            }
        }
        queue_watchers(c, "change", change, repo, by.unwrap_or("roll"), None, told.iter().map(String::as_str))?;
    }
    Ok(())
}

/// The person who turned auto-land on, told it landed their pull request or went off by itself
/// (a conflict, their access, someone else closing it): `auto_land` (the change's state says which).
pub(crate) fn auto_land(c: &Conn<'_>, to: &str, change: &str, repo: &str) -> code_sql::Result<()> {
    put(c, to, "auto_land", "change", change, repo, "roll", None)
}

/// The repo's watchers (`all`) are to hear of `subject` (`subscribed`), but none in `told`: one
/// row in the write that caused it, so a crash never loses it; [`Code::fan_out_watchers`] tells
/// them after it, every one, a page at a time. Only when the repo has a watcher.
fn queue_watchers<'t>(c: &Conn<'_>, kind: &str, subject: &str, repo: &str, actor: &str, comment: Option<&str>, told: impl Iterator<Item = &'t str>) -> code_sql::Result<()> {
    if c.query("SELECT 1 FROM repo_watches WHERE repo_id = ? AND level = 'all' LIMIT 1", [repo], |r| r.get::<_, i64>(0))?.is_empty() {
        return Ok(());
    }
    let told: Vec<&str> = told.collect();
    c.execute(
        "INSERT INTO inbox_fanout (id, repo_id, subject_kind, subject_id, actor, comment_id, told, created_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![new_id("ifo"), repo, kind, subject, actor, comment, serde_json::to_string(&told).unwrap_or_else(|_| "[]".into()), code_store::now_ms()],
    )?;
    Ok(())
}

/// A pull request or issue a person opened (in the write that says who): those watching the repo
/// for all its activity hear of it (`subscribed`), never the person who opened it. Imports (no
/// person) tell nobody: an import mustn't flood a watcher.
pub(crate) fn opened(c: &Conn<'_>, kind: &str, subject: &str, repo: &str, by: &str) -> code_sql::Result<()> {
    queue_watchers(c, kind, subject, repo, by, None, std::iter::once(by))
}

/// Watchers one fan-out write reaches.
const FANOUT_PAGE: usize = 200;
/// How often the fan-out looks for work.
const FANOUT_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// Tell the repos' watchers what's queued for them (`inbox_fanout`), on one node at a time, every
/// couple of seconds. Needs a Tokio runtime.
pub(crate) fn start_fanout(code: &Arc<Code>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let weak = Arc::downgrade(code);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(FANOUT_EVERY).await;
            let Some(code) = weak.upgrade() else { return };
            if code.singleton("inbox-fanout")
                && let Err(e) = code.fan_out_watchers_paged(FANOUT_PAGE)
            {
                tracing::warn!(error = %e, "telling repos' watchers");
            }
        }
    });
}

struct Fanout {
    id: String,
    repo: String,
    kind: String,
    subject: String,
    actor: String,
    comment: Option<String>,
    told: Vec<String>,
    cursor: Option<(i64, String)>,
}

impl Code {
    /// Every queued fan-out, done: each watcher of the repo who reads it now and wasn't told in
    /// the write that queued it gets their `subscribed` row. Returns how many rows it wrote.
    pub fn fan_out_watchers(&self) -> Result<usize> {
        self.fan_out_watchers_paged(FANOUT_PAGE)
    }

    /// [`Code::fan_out_watchers`], `page` watchers a write (each page's rows and the cursor past
    /// it in one write: a crash goes on from the last page done).
    pub fn fan_out_watchers_paged(&self, page: usize) -> Result<usize> {
        let page = page.max(1);
        let queued: Vec<Fanout> = self.db.sql().query(
            "SELECT id, repo_id, subject_kind, subject_id, actor, comment_id, told, cursor_at, cursor_owner FROM inbox_fanout ORDER BY created_ms, id LIMIT 50",
            (),
            |r| {
                Ok(Fanout {
                    id: r.get(0)?,
                    repo: r.get(1)?,
                    kind: r.get(2)?,
                    subject: r.get(3)?,
                    actor: r.get(4)?,
                    comment: r.get(5)?,
                    told: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
                    cursor: match (r.get::<_, Option<i64>>(7)?, r.get::<_, Option<String>>(8)?) {
                        (Some(at), Some(o)) => Some((at, o)),
                        _ => None,
                    },
                })
            },
        )?;
        let mut wrote = 0;
        for mut f in queued {
            let Some(r) = self.db.repo_by_id(&f.repo)? else {
                self.db.sql().execute("DELETE FROM inbox_fanout WHERE id = ?", [f.id.as_str()])?;
                continue;
            };
            loop {
                let (at, owner) = f.cursor.clone().unwrap_or((i64::MIN, String::new()));
                let watchers: Vec<(i64, String)> = self.db.sql().query(
                    "SELECT at, owner_id FROM repo_watches WHERE repo_id = ? AND level = 'all' AND (at > ? OR (at = ? AND owner_id > ?)) ORDER BY at, owner_id LIMIT ?",
                    params![f.repo, at, at, owner, page as i64],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )?;
                let last = watchers.len() < page;
                // Who reads the repo now (one who lost access takes nobody's place), read before the write.
                let mut to = Vec::new();
                for (_, w) in &watchers {
                    if !f.told.contains(w) && self.person_caller(w)?.is_some_and(|p| Code::can_read(&p, &r)) {
                        to.push(w.clone());
                    }
                }
                let next = watchers.last().cloned();
                wrote += to.len();
                self.db.sql().write(|c| {
                    for w in &to {
                        put(c, w, "subscribed", &f.kind, &f.subject, &f.repo, &f.actor, f.comment.as_deref())?;
                    }
                    if last {
                        c.execute("DELETE FROM inbox_fanout WHERE id = ?", [f.id.as_str()])?;
                    } else if let Some((at, owner)) = &next {
                        c.execute("UPDATE inbox_fanout SET cursor_at = ?, cursor_owner = ? WHERE id = ?", params![at, owner, f.id])?;
                    }
                    Ok::<_, Error>(())
                })?;
                if last {
                    break;
                }
                f.cursor = next;
            }
        }
        Ok(wrote)
    }
}

fn followers(c: &Conn<'_>, kind: &str, subject: &str) -> code_sql::Result<Vec<String>> {
    c.query(
        "SELECT owner_id FROM inbox_follows WHERE subject_kind = ? AND subject_id = ? ORDER BY at, owner_id LIMIT ?",
        params![kind, subject, REPLY_MAX as i64],
        |r| r.get(0),
    )
}

/// Who a new comment on a pull request's diff tells, in its own write: the people it mentions
/// (`mentioned`, from [`mentioned`] before the write), then the thread's other people and whoever
/// opened the pull request. Its callers pass only roll's own comments: one synced from a host
/// (GitHub's) told its people there, and a sync of old ones mustn't flood anyone.
/// A review's author as an owner (a person), or by its name for anyone else (an agent, a review
/// app, roll's reviewer): their comments on your pull request are news too, as GitHub's bots' are.
fn review_actor(c: &Conn<'_>, author: &Reviewer) -> code_sql::Result<String> {
    Ok(match author.kind {
        ReviewerKind::User => c
            .query("SELECT id FROM owners WHERE name = ? AND kind = 'user'", [author.name.to_ascii_lowercase()], |r| r.get::<_, String>(0))?
            .into_iter()
            .next()
            .unwrap_or_else(|| author.name.clone()),
        _ => author.name.clone(),
    })
}

/// The people review text on a change mentions, told (`mention`), its author never: a review's
/// summary, or the names an edit of a comment added.
pub(crate) fn review_mentions(c: &Conn<'_>, change: &str, repo: &str, author: &Reviewer, comment: Option<&str>, mentioned: &[String]) -> code_sql::Result<()> {
    let actor = review_actor(c, author)?;
    let mut told: HashSet<String> = HashSet::from([actor.clone()]);
    for to in mentioned {
        if told.insert(to.clone()) {
            put(c, to, "mention", "change", change, repo, &actor, comment)?;
        }
    }
    Ok(())
}

pub(crate) fn review_comment(c: &Conn<'_>, thread: &str, repo: &str, author: &Reviewer, comment: &str, mentioned: &[String]) -> code_sql::Result<()> {
    let Some(change) = c.query("SELECT change_id FROM review_threads WHERE id = ?", [thread], |r| r.get::<_, String>(0))?.into_iter().next() else { return Ok(()) };
    let actor = review_actor(c, author)?;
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
    people.extend(c.query("SELECT assignee FROM changes WHERE id = ?", [change.as_str()], |r| r.get::<_, Option<String>>(0))?.into_iter().flatten());
    // Those subscribed to the pull request: a comment on its diff is a comment there too.
    people.extend(followers(c, "change", &change)?);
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
        .route("/v1/code/inbox/unread", post(unread))
        .route("/v1/code/inbox/undone", post(undone))
        .route("/v1/code/changes/{id}/mute", get(muted_change).put(mute_change).delete(unmute_change))
        .route("/v1/code/work/{id}/mute", get(muted_work).put(mute_work).delete(unmute_work))
        .route("/v1/code/changes/{id}/subscription", axum::routing::put(subscribe_change).delete(unsubscribe_change))
        .route("/v1/code/work/{id}/subscription", axum::routing::put(subscribe_work).delete(unsubscribe_work))
        .route("/v1/code/repos/{owner}/{repo}/watch", get(watching).put(watch).delete(unwatch))
}

/// The levels a person watches a repo at (GitHub's Watch): `participating` (no row), `all`, `ignore`.
const WATCH_LEVELS: [&str; 3] = ["participating", "all", "ignore"];

/// `GET /repos/{owner}/{repo}/watch` → `{level}`: the caller's (`participating` for anyone who
/// isn't a person).
async fn watching(State(code): S, caller: Caller, axum::extract::Path((owner, repo)): axum::extract::Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let level = match person(&code, &caller)? {
        Some(me) => code.db.sql().query("SELECT level FROM repo_watches WHERE repo_id = ? AND owner_id = ?", params![r.id, me], |x| x.get::<_, String>(0))?.into_iter().next(),
        None => None,
    };
    Ok(Json(json!({ "level": level.unwrap_or_else(|| "participating".into()) })))
}

/// `PUT /repos/{owner}/{repo}/watch {level}`: a person's own (`not_a_person` for anyone else).
async fn watch(State(code): S, caller: Caller, axum::extract::Path((owner, repo)): axum::extract::Path<(String, String)>, crate::api::Body(b): crate::api::Body) -> Result<Json<Value>> {
    let level = b.get("level").and_then(Value::as_str).filter(|l| WATCH_LEVELS.contains(l)).ok_or_else(|| Error::Invalid("level is participating, all or ignore".into()))?;
    set_watch(&code, &caller, &owner, &repo, level)
}

/// `DELETE /repos/{owner}/{repo}/watch`: back to participating.
async fn unwatch(State(code): S, caller: Caller, axum::extract::Path((owner, repo)): axum::extract::Path<(String, String)>) -> Result<Json<Value>> {
    set_watch(&code, &caller, &owner, &repo, "participating")
}

fn set_watch(code: &Code, caller: &Caller, owner: &str, repo: &str, level: &str) -> Result<Json<Value>> {
    let r = code.readable(caller, owner, repo)?;
    let me = person(code, caller)?.ok_or_else(|| Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::WATCHING.into()))?;
    let at = code_store::now_ms() / 1000;
    code.db.sql().write(|c| {
        if level == "participating" {
            c.execute("DELETE FROM repo_watches WHERE repo_id = ? AND owner_id = ?", params![r.id, me])?;
        } else {
            c.execute(
                "INSERT INTO repo_watches (repo_id, owner_id, level, at) VALUES (?, ?, ?, ?) ON CONFLICT (repo_id, owner_id) DO UPDATE SET level = excluded.level, at = excluded.at",
                params![r.id, me, level, at],
            )?;
        }
        Ok::<_, Error>(())
    })?;
    Ok(Json(json!({ "level": level })))
}

/// The change or issue `id` as `caller` reads it, as the inbox names it.
fn subject(code: &Code, caller: &Caller, kind: &'static str, id: &str) -> Result<String> {
    Ok(match kind {
        "change" => code.readable_change(caller, id)?.1.id,
        _ => code.readable_work(caller, id)?.1.id,
    })
}

/// `GET …/mute`: whether the signed-in person muted this pull request or issue, or subscribed to it.
fn is_muted(code: &Code, caller: &Caller, kind: &'static str, id: &str) -> Result<Json<Value>> {
    let sid = subject(code, caller, kind, id)?;
    let Some(me) = person(code, caller)? else { return Ok(Json(json!({ "muted": false, "subscribed": false }))) };
    let has = |table: &str| -> Result<bool> {
        Ok(!code.db.sql().query(&format!("SELECT 1 FROM {table} WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?"), params![me, kind, sid], |r| r.get::<_, i64>(0))?.is_empty())
    };
    Ok(Json(json!({ "muted": has("inbox_mutes")?, "subscribed": has("inbox_follows")? })))
}

/// `PUT` (`on`) or `DELETE …/subscription`: a person subscribing to a pull request or issue they
/// read (GitHub's Subscribe), idempotent both ways. Subscribing unmutes it.
fn set_subscribed(code: &Code, caller: &Caller, kind: &'static str, id: &str, on: bool) -> Result<StatusCode> {
    let sid = subject(code, caller, kind, id)?;
    let Some(me) = person(code, caller)? else { return Err(Error::Forbidden("subscribing is a signed-in person's".into())) };
    code.db.sql().write(|c| {
        if on {
            c.execute("INSERT INTO inbox_follows (owner_id, subject_kind, subject_id, at) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING", params![me, kind, sid, now()])?;
            c.execute("DELETE FROM inbox_mutes WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![me, kind, sid])?;
        } else {
            c.execute("DELETE FROM inbox_follows WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![me, kind, sid])?;
        }
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn subscribe_change(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_subscribed(&code, &caller, "change", &id, true)
}
async fn unsubscribe_change(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_subscribed(&code, &caller, "change", &id, false)
}
async fn subscribe_work(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_subscribed(&code, &caller, "work", &id, true)
}
async fn unsubscribe_work(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_subscribed(&code, &caller, "work", &id, false)
}

/// `PUT` (`on`) or `DELETE …/mute`: a person's own, idempotent both ways. Muting leaves their row
/// as it is (read, done or not): it only stops new ones but a mention.
fn set_muted(code: &Code, caller: &Caller, kind: &'static str, id: &str, on: bool) -> Result<StatusCode> {
    let sid = subject(code, caller, kind, id)?;
    let Some(me) = person(code, caller)? else { return Err(Error::Forbidden("muting is a signed-in person's".into())) };
    code.db.sql().write(|c| {
        if on {
            c.execute(
                "INSERT INTO inbox_mutes (owner_id, subject_kind, subject_id, at) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![me, kind, sid, now()],
            )?;
            // Muted, no longer subscribed.
            c.execute("DELETE FROM inbox_follows WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![me, kind, sid])?;
        } else {
            c.execute("DELETE FROM inbox_mutes WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![me, kind, sid])?;
        }
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn muted_change(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<Json<Value>> {
    is_muted(&code, &caller, "change", &id)
}
async fn muted_work(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<Json<Value>> {
    is_muted(&code, &caller, "work", &id)
}
async fn mute_change(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_muted(&code, &caller, "change", &id, true)
}
async fn unmute_change(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_muted(&code, &caller, "change", &id, false)
}
async fn mute_work(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_muted(&code, &caller, "work", &id, true)
}
async fn unmute_work(State(code): S, caller: Caller, axum::extract::Path(id): axum::extract::Path<String>) -> Result<StatusCode> {
    set_muted(&code, &caller, "work", &id, false)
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
    /// Only unread rows.
    unread: Option<bool>,
    /// Only rows for these reasons, comma-separated ([`REASONS`]).
    reason: Option<String>,
    /// Only rows of this repo (`owner/name`, one the caller reads).
    repo: Option<String>,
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

/// The list's filters as SQL (`AND …`): only unread rows, these reasons (comma-separated), one
/// repo the caller reads. Their words are checked against fixed sets and the repo's id is roll's
/// own, so they're written into the SQL as is; the marks take the same ones.
fn filter_sql(code: &Code, caller: &Caller, unread: bool, reason: Option<&str>, repo: Option<&str>) -> Result<String> {
    let mut filters = String::new();
    if unread {
        filters.push_str(" AND read_at IS NULL");
    }
    if let Some(rs) = reason.filter(|r| !r.is_empty()) {
        let rs: Vec<&str> = rs.split(',').map(str::trim).collect();
        if let Some(bad) = rs.iter().find(|r| !REASONS.contains(r)) {
            return Err(Error::Invalid(format!("reason {bad:?} isn't one of {}", REASONS.join(", "))));
        }
        filters.push_str(&format!(" AND reason IN ({})", rs.iter().map(|r| format!("'{r}'")).collect::<Vec<_>>().join(", ")));
    }
    if let Some(full) = repo.filter(|r| !r.is_empty()) {
        let (o, n) = full.split_once('/').ok_or_else(|| Error::Invalid("repo is owner/name".into()))?;
        let r = code.readable(caller, o, n)?;
        filters.push_str(&format!(" AND repo_id = '{}'", r.id.replace('\'', "")));
    }
    Ok(filters)
}

/// `GET /v1/code/inbox`: the caller's rows, newest first, in repos they read now (the rest are
/// never read, so they can't crowd out a page).
async fn list(State(code): S, caller: Caller, Query(q): Query<ListQuery>) -> Result<Json<Vec<Value>>> {
    let Some(me) = person(&code, &caller)? else {
        // An agent's token (a bot's turn's too) is told it has none; the operator's reads none.
        if caller.agent().is_some() {
            return Err(Error::Forbidden("an inbox is a person's: an agent's token (agent:<name>) has none, so read it with the person's own token".into()));
        }
        return Ok(Json(Vec::new()));
    };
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
    let filters = filter_sql(&code, &caller, q.unread.unwrap_or(false), q.reason.as_deref(), q.repo.as_deref())?;
    // Only the repos the caller reads now, worked out first: rows in a repo they left, however
    // many, never take the place of the ones after them. Repo ids are roll's own, so they're
    // written into the SQL as is.
    let theirs: Vec<String> =
        code.db.sql().query("SELECT repo_id FROM inbox WHERE owner_id = ? GROUP BY repo_id ORDER BY MAX(updated_at) DESC LIMIT ?", params![me, SCAN as i64], |r| r.get(0))?;
    let reads = readable(&code, &caller, theirs)?;
    if reads.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let only = reads.keys().map(|id| format!("'{}'", id.replace('\'', ""))).collect::<Vec<_>>().join(", ");
    let which = format!("{which}{filters} AND repo_id IN ({only})");
    let sql = format!(
        "SELECT id, subject_kind, subject_id, repo_id, reason, actor, comment_id, updated_at, read_at, done_at FROM inbox \
         WHERE owner_id = ? AND (updated_at < ? OR (updated_at = ? AND id < ?)) {which} ORDER BY updated_at DESC, id DESC LIMIT ?"
    );
    // Pages of rows until the answer is full: rows in repos the caller can't read now (a repo they
    // left) are skipped, and must never hide the ones after them.
    let mut cursor = (before, before_id);
    let mut repos: HashMap<String, Option<RepoRow>> = reads.into_iter().map(|(id, r)| (id, Some(r))).collect();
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
            // A release: its tag (its title shows; one made a draft again, or deleted, has nothing to open).
            let mut tag = None;
            let subject: Option<(i64, String, String, bool)> = if row.kind == "release" {
                code.db
                    .sql()
                    .query("SELECT tag, name, prerelease FROM releases WHERE id = ? AND draft = 0", [row.subject.as_str()], |s| {
                        Ok((s.get::<_, String>(0)?, s.get::<_, String>(1)?, s.get::<_, bool>(2)?))
                    })?
                    .into_iter()
                    .next()
                    .map(|(t, name, pre)| {
                        let title = if name.is_empty() { t.clone() } else { name };
                        tag = Some(t);
                        (0, title, if pre { "prerelease" } else { "published" }.to_string(), false)
                    })
            } else {
                // Written by someone who can't push (an issue anyone opened, a fork's pull request).
                let sql = if row.kind == "work" {
                    "SELECT number, title, state, outside FROM work_items WHERE id = ?"
                } else {
                    "SELECT number, title, state, CASE WHEN trusted = 0 THEN 1 ELSE 0 END FROM changes WHERE id = ?"
                };
                code.db
                    .sql()
                    .query(sql, [row.subject.as_str()], |s| Ok((s.get(0)?, s.get(1)?, s.get(2)?, s.get::<_, i64>(3)? != 0)))?
                    .into_iter()
                    .next()
            };
            // A subject deleted since (a repo's issue removed): nothing to open.
            let Some((number, title, state, outside)) = subject else { continue };
            let excerpt = match &row.comment {
                Some(id) => crate::bots::comments::excerpt(&code, r, id)?,
                None => None,
            };
            out.push(json!({
                "id": row.id,
                "reason": row.reason,
                "read": row.read,
                "done": row.done,
                "updated_at": row.at / 1000,
                "cursor": row.at,
                "repo": r.full_name(),
                "subject": { "kind": row.kind, "id": row.subject, "number": number, "title": title, "state": state, "tag": tag, "outside": outside },
                "actor": crate::bots::comments::author_json(&code, &row.actor, Some(&r.owner_id)),
                "comment": row.comment,
                "excerpt": excerpt,
                "muted": !code.db.sql().query("SELECT 1 FROM inbox_mutes WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![me, row.kind, row.subject], |r| r.get::<_, i64>(0))?.is_empty(),
            }));
        }
        if out.len() >= limit || page < SCAN {
            break;
        }
    }
    Ok(Json(out))
}

/// `GET /v1/code/inbox/count` → `{unread, latest}`: the caller's unread rows in repos they read now
/// (the sidebar's count), from the same newest 1,000 repos the list reads, and when the newest row
/// that isn't done changed (unix ms; an open inbox reads again when it moves).
async fn count(State(code): S, caller: Caller) -> Result<Json<Value>> {
    let Some(me) = person(&code, &caller)? else { return Ok(Json(json!({ "unread": 0, "latest": 0 }))) };
    let by_repo: Vec<(String, i64, i64)> = code.db.sql().query(
        "SELECT repo_id, SUM(CASE WHEN read_at IS NULL THEN 1 ELSE 0 END), MAX(updated_at) FROM inbox WHERE owner_id = ? AND done_at IS NULL \
         GROUP BY repo_id ORDER BY MAX(updated_at) DESC LIMIT ?",
        params![me, SCAN as i64],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let repos = readable(&code, &caller, by_repo.iter().map(|(r, ..)| r.clone()))?;
    let theirs = by_repo.iter().filter(|(r, ..)| repos.contains_key(r));
    let unread: i64 = theirs.clone().map(|(_, n, _)| n).sum();
    let latest: i64 = theirs.map(|(.., at)| *at).max().unwrap_or(0);
    Ok(Json(json!({ "unread": unread, "latest": latest })))
}

#[derive(Deserialize)]
struct Mark {
    /// The rows to mark; none: every row of the caller's up to `upto`.
    ids: Option<Vec<String>>,
    /// Without `ids`: rows up to this `cursor` only (the newest the caller had seen), so rows that
    /// came after it aren't marked unseen.
    upto: Option<i64>,
    /// Without `ids`: only the rows the list's filters show (GitHub marks what the filter shows).
    #[serde(default)]
    unread: bool,
    reason: Option<String>,
    repo: Option<String>,
}

/// `POST /v1/code/inbox/read`: rows read (they stay in the list).
async fn read(State(code): S, caller: Caller, Json(m): Json<Mark>) -> Result<StatusCode> {
    mark(&code, &caller, m, "UPDATE inbox SET read_at = ? WHERE owner_id = ? AND read_at IS NULL")
}

/// `POST /v1/code/inbox/done`: rows done (out of the list until something new happens there).
async fn done(State(code): S, caller: Caller, Json(m): Json<Mark>) -> Result<StatusCode> {
    mark(&code, &caller, m, "UPDATE inbox SET done_at = ?, read_at = COALESCE(read_at, ?) WHERE owner_id = ? AND done_at IS NULL")
}

#[derive(Deserialize)]
struct Unread {
    ids: Vec<String>,
}

/// `POST /v1/code/inbox/unread`: rows back to unread (GitHub's Mark as unread), by id only; done
/// rows stay done. Ids that aren't the caller's change nothing.
async fn unread(State(code): S, caller: Caller, Json(u): Json<Unread>) -> Result<StatusCode> {
    let Some(me) = person(&code, &caller)? else { return Err(Error::Forbidden("an inbox is a signed-in person's".into())) };
    if u.ids.len() > IDS_MAX {
        return Err(Error::Invalid(format!("at most {IDS_MAX} ids at once")));
    }
    code.db.sql().write(|c| {
        for id in &u.ids {
            c.execute("UPDATE inbox SET read_at = NULL WHERE owner_id = ? AND id = ?", params![me, id])?;
        }
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/code/inbox/undone`: done rows back in the list (an undo of Done), by id only.
async fn undone(State(code): S, caller: Caller, Json(u): Json<Unread>) -> Result<StatusCode> {
    let Some(me) = person(&code, &caller)? else { return Err(Error::Forbidden("an inbox is a signed-in person's".into())) };
    if u.ids.len() > IDS_MAX {
        return Err(Error::Invalid(format!("at most {IDS_MAX} ids at once")));
    }
    code.db.sql().write(|c| {
        for id in &u.ids {
            c.execute("UPDATE inbox SET done_at = NULL WHERE owner_id = ? AND id = ?", params![me, id])?;
        }
        Ok::<_, Error>(())
    })?;
    Ok(StatusCode::NO_CONTENT)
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
    let filters = if m.ids.is_none() { filter_sql(code, caller, m.unread, m.reason.as_deref(), m.repo.as_deref())? } else { String::new() };
    code.db.sql().write(|c| {
        let t = now();
        let run = |id: Option<&str>| -> code_sql::Result<usize> {
            match (twice, id) {
                (false, None) => c.execute(&format!("{sql} AND updated_at <= ?{filters}"), params![t, me, upto]),
                (true, None) => c.execute(&format!("{sql} AND updated_at <= ?{filters}"), params![t, t, me, upto]),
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
