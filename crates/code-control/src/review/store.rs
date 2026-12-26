//! Reviews, threads, comments, review settings and requests, review apps and their deliveries
//! in control.db. Rows keep their insertion order through `rowid` (SQLite's, or the identity
//! column code-sql gives every such table on Postgres).

use super::{Comment, Review, Reviewer, ReviewerKind, Thread, Verdict};
use crate::db::{Db, now};
use crate::kept::Kept;
use anyhow::Result;
use code_sql::{OptionalExtension, Row, params};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reviews (
    id TEXT PRIMARY KEY,
    change_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    head TEXT NOT NULL,
    reviewer_kind TEXT NOT NULL,
    reviewer_name TEXT NOT NULL,
    reviewer_app TEXT,
    verdict TEXT NOT NULL,
    body TEXT NOT NULL,
    source TEXT NOT NULL,
    external_id TEXT,
    url TEXT,
    -- Its author can't push to the repo: MCP's lockdown withholds it.
    outside INTEGER NOT NULL DEFAULT 0,
    dismissed_at INTEGER,
    dismissed_by TEXT,
    dismiss_reason TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS reviews_change ON reviews (change_id);
CREATE UNIQUE INDEX IF NOT EXISTS reviews_external ON reviews (repo_id, source, external_id) WHERE external_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS review_threads (
    id TEXT PRIMARY KEY,
    change_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    review_id TEXT,
    path TEXT NOT NULL,
    side TEXT NOT NULL,
    original_line INTEGER NOT NULL,
    original_start_line INTEGER NOT NULL,
    original_revision INTEGER NOT NULL,
    line INTEGER NOT NULL,
    start_line INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    -- The changeset the current lines are in (the change's head, or its base for `old`).
    at TEXT NOT NULL,
    outdated INTEGER NOT NULL DEFAULT 0,
    resolved_at INTEGER,
    resolved_by TEXT,
    source TEXT NOT NULL,
    external_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS review_threads_change ON review_threads (change_id);
CREATE UNIQUE INDEX IF NOT EXISTS review_threads_external ON review_threads (repo_id, source, external_id) WHERE external_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS review_comments (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    author_kind TEXT NOT NULL,
    author_name TEXT NOT NULL,
    author_app TEXT,
    body TEXT NOT NULL,
    source TEXT NOT NULL,
    external_id TEXT,
    -- Its author can't push to the repo: MCP's lockdown withholds it.
    outside INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS review_comments_thread ON review_comments (thread_id);
CREATE UNIQUE INDEX IF NOT EXISTS review_comments_external ON review_comments (repo_id, source, external_id) WHERE external_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS review_settings (
    repo_id TEXT PRIMARY KEY,
    rules TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
-- A review someone (roll's reviewer, a required review app) owes a change's head.
CREATE TABLE IF NOT EXISTS review_requests (
    change_id TEXT NOT NULL,
    reviewer_kind TEXT NOT NULL,
    reviewer_name TEXT NOT NULL,
    reviewer_app TEXT NOT NULL DEFAULT '',
    head TEXT NOT NULL,
    required INTEGER NOT NULL,
    requested_at INTEGER NOT NULL,
    done_at INTEGER,
    PRIMARY KEY (change_id, reviewer_kind, reviewer_name, reviewer_app, head)
);
CREATE TABLE IF NOT EXISTS review_apps (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    name_lower TEXT NOT NULL,
    -- Sealed to the app when url_sealed is 1 (crate::kept).
    webhook_url TEXT NOT NULL,
    events TEXT NOT NULL,
    repos TEXT NOT NULL,
    required INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 1,
    -- Sealed to the app when secret_sealed is 1 (crate::kept).
    secret TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    secret_sealed INTEGER NOT NULL DEFAULT 0,
    url_sealed INTEGER NOT NULL DEFAULT 0,
    UNIQUE (owner_id, name_lower)
);
CREATE TABLE IF NOT EXISTS review_deliveries (
    id TEXT PRIMARY KEY,
    app_id TEXT NOT NULL,
    event TEXT NOT NULL,
    payload TEXT NOT NULL,
    -- pending, delivered or failed (gave up)
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    -- Unix milliseconds.
    next_at INTEGER NOT NULL,
    last_status INTEGER,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    delivered_at INTEGER,
    -- The start of the last attempt's response body (LAST_RESPONSE_BYTES at most).
    last_response TEXT
);
CREATE INDEX IF NOT EXISTS review_deliveries_due ON review_deliveries (state, next_at);
CREATE INDEX IF NOT EXISTS review_deliveries_app ON review_deliveries (app_id);
"#;

/// A new pending delivery: `(id, app_id, event, payload, next_at ms, created_at s)`.
pub(crate) const INSERT_DELIVERY: &str =
    "INSERT INTO review_deliveries (id, app_id, event, payload, state, next_at, created_at) VALUES (?, ?, ?, ?, 'pending', ?, ?)";

fn reviewer(kind: String, name: String, app: Option<String>) -> Reviewer {
    Reviewer { kind: ReviewerKind::parse(&kind), name, app: app.filter(|a| !a.is_empty()) }
}

const REVIEW_COLS: &str = "id, change_id, revision, head, reviewer_kind, reviewer_name, reviewer_app, verdict, body, source, url, \
                           dismissed_at, dismissed_by, dismiss_reason, created_at, updated_at, external_id, rowid, ai, outside";

fn review_row(r: &Row<'_>) -> code_sql::Result<Review> {
    Ok(Review {
        id: r.get(0)?,
        change: r.get(1)?,
        revision: r.get::<_, i64>(2)? as u64,
        head: r.get(3)?,
        reviewer: reviewer(r.get(4)?, r.get(5)?, r.get(6)?),
        verdict: Verdict::parse(&r.get::<_, String>(7)?).unwrap_or(Verdict::Comment),
        body: r.get(8)?,
        source: r.get(9)?,
        url: crate::db::link(r.get(10)?),
        dismissed: r.get::<_, Option<i64>>(11)?.is_some(),
        dismissed_by: r.get(12)?,
        dismiss_reason: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        external_id: r.get(16)?,
        seq: r.get(17)?,
        ai: r.get::<_, Option<String>>(18)?.and_then(|a| serde_json::from_str(&a).ok()),
        outside: r.get::<_, i64>(19)? != 0,
        decides: super::decides(&r.get::<_, String>(9)?),
        stale: false,
        threads: None,
    })
}

const THREAD_COLS: &str = "id, change_id, review_id, path, side, original_line, original_start_line, original_revision, line, \
                           start_line, revision, at, outdated, resolved_at, resolved_by, source, created_at, updated_at, external_id";

fn thread_row(r: &Row<'_>) -> code_sql::Result<Thread> {
    Ok(Thread {
        id: r.get(0)?,
        change: r.get(1)?,
        review: r.get(2)?,
        path: r.get(3)?,
        side: r.get(4)?,
        original_line: r.get::<_, i64>(5)? as u64,
        original_start_line: r.get::<_, i64>(6)? as u64,
        original_revision: r.get::<_, i64>(7)? as u64,
        line: r.get::<_, i64>(8)? as u64,
        start_line: r.get::<_, i64>(9)? as u64,
        revision: r.get::<_, i64>(10)? as u64,
        at: r.get(11)?,
        outdated: r.get::<_, i64>(12)? != 0,
        resolved: r.get::<_, Option<i64>>(13)?.is_some(),
        resolved_at: r.get(13)?,
        resolved_by: r.get(14)?,
        source: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        external_id: r.get(18)?,
        comments: Vec::new(),
    })
}

const COMMENT_COLS: &str = "id, thread_id, author_kind, author_name, author_app, body, source, created_at, updated_at, external_id, outside";

fn comment_row(r: &Row<'_>) -> code_sql::Result<Comment> {
    let body: String = r.get(5)?;
    let author = reviewer(r.get(2)?, r.get(3)?, r.get(4)?);
    let finding = (author.kind == super::ReviewerKind::Roll)
        .then(|| code_review::engine::parse_finding(&body))
        .flatten()
        .map(|(severity, title, confidence)| serde_json::json!({ "severity": severity, "title": title, "confidence": confidence }));
    Ok(Comment {
        id: r.get(0)?,
        thread: r.get(1)?,
        author,
        finding,
        suggestion: super::lines::suggestion(&body),
        body,
        source: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        mirrored: r.get::<_, Option<String>>(9)?.is_some(),
        external_id: r.get(9)?,
        outside: r.get::<_, i64>(10)? != 0,
    })
}

/// A new review, as stored.
pub struct NewReview<'a> {
    pub id: &'a str,
    pub change_id: &'a str,
    pub repo_id: &'a str,
    pub revision: u64,
    pub head: &'a str,
    pub reviewer: &'a Reviewer,
    pub verdict: Verdict,
    pub body: &'a str,
    pub source: &'a str,
    pub external_id: Option<&'a str>,
    pub url: Option<&'a str>,
    /// Its author can't push to the repo (see [`super::Review::outside`]).
    pub outside: bool,
    /// Who gave it (an owner or bot id, `roll`), when it tells whoever opened the change: a review
    /// given on roll (one synced from a host told its people there).
    pub tells_opener: Option<&'a str>,
}

/// A new thread, as stored.
pub struct NewThread<'a> {
    pub id: &'a str,
    pub change_id: &'a str,
    pub repo_id: &'a str,
    pub review_id: Option<&'a str>,
    pub path: &'a str,
    pub side: &'a str,
    pub line: u64,
    pub start_line: u64,
    pub revision: u64,
    pub at: &'a str,
    pub source: &'a str,
    pub external_id: Option<&'a str>,
}

/// A review app, as stored.
#[derive(Clone, Debug)]
pub struct AppRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    /// Where deliveries go, as it's kept (`Debug` never shows it).
    pub webhook_url: Kept,
    pub events: Vec<String>,
    /// Repo ids; empty: every repo of the owner.
    pub repos: Vec<String>,
    pub required: bool,
    pub active: bool,
    /// The signing secret as it's kept (`Debug` never shows it).
    pub secret: Kept,
    pub created_at: i64,
    pub updated_at: i64,
}

const APP_COLS: &str = "id, owner_id, name, webhook_url, events, repos, required, active, secret, created_at, updated_at, secret_sealed, url_sealed";

fn app_row(r: &Row<'_>) -> code_sql::Result<AppRow> {
    Ok(AppRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        webhook_url: Kept::from_columns(r.get(3)?, r.get(12)?),
        events: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
        repos: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        required: r.get::<_, i64>(6)? != 0,
        active: r.get::<_, i64>(7)? != 0,
        secret: Kept::from_columns(r.get(8)?, r.get(11)?),
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

#[derive(Clone, Debug)]
pub struct DeliveryRow {
    pub id: String,
    pub app_id: String,
    pub event: String,
    pub payload: String,
    pub state: String,
    pub attempts: i64,
    pub next_at: i64,
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
    pub last_response: Option<String>,
}

const DELIVERY_COLS: &str = "id, app_id, event, payload, state, attempts, next_at, last_status, last_error, created_at, delivered_at, last_response";

fn delivery_row(r: &Row<'_>) -> code_sql::Result<DeliveryRow> {
    let (event, payload): (String, String) = (r.get(2)?, r.get(3)?);
    // One kept from when a turn's event said what bots told each other, and what its receiver
    // answered to that.
    let unsaid = crate::bots::exchanges::unsaid_delivery(&event, &payload);
    let last_response = if unsaid.is_some() { None } else { r.get(11)? };
    Ok(DeliveryRow {
        id: r.get(0)?,
        app_id: r.get(1)?,
        event,
        payload: unsaid.unwrap_or(payload),
        state: r.get(4)?,
        attempts: r.get(5)?,
        next_at: r.get(6)?,
        last_status: r.get(7)?,
        last_error: r.get(8)?,
        created_at: r.get(9)?,
        delivered_at: r.get(10)?,
        last_response,
    })
}

impl Db {
    // ── reviews ──

    /// Insert a review, promising its `review` event to the repo's webhooks in the same
    /// transaction (see [`crate::webhooks::Promises`]).
    pub fn insert_review(&self, n: &NewReview) -> Result<crate::webhooks::Promises> {
        let t = now();
        self.write(|c| {
            c.execute(
                "INSERT INTO reviews (id, change_id, repo_id, revision, head, reviewer_kind, reviewer_name, reviewer_app, verdict, body, \
                 source, external_id, url, outside, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    n.id,
                    n.change_id,
                    n.repo_id,
                    n.revision as i64,
                    n.head,
                    n.reviewer.kind.as_str(),
                    n.reviewer.name,
                    n.reviewer.app,
                    n.verdict.as_str(),
                    n.body,
                    n.source,
                    n.external_id,
                    n.url,
                    n.outside as i64,
                    t,
                    t
                ],
            )?;
            if let Some(by) = n.tells_opener {
                crate::inbox::outcome(c, n.change_id, n.repo_id, "reviewed", Some(by))?;
            }
            let mut p = crate::webhooks::Promises::default();
            p.promise(c, n.repo_id, "review", n.id, None)?;
            Ok(p)
        })
    }

    pub fn review(&self, id: &str) -> Result<Option<Review>> {
        Ok(self.sql().query_row(&format!("SELECT {REVIEW_COLS} FROM reviews WHERE id = ?"), [id], review_row).optional()?)
    }

    /// A review by its id at `source` (posted there by roll, or made there).
    pub fn review_by_external(&self, repo_id: &str, source: &str, external_id: &str) -> Result<Option<Review>> {
        Ok(self
            .sql()
            .query_row(
                &format!("SELECT {REVIEW_COLS} FROM reviews WHERE repo_id = ? AND (source = ? OR source = 'roll') AND external_id = ?"),
                params![repo_id, source, external_id],
                review_row,
            )
            .optional()?)
    }

    pub fn reviews(&self, change_id: &str) -> Result<Vec<Review>> {
        Ok(self.sql().query(&format!("SELECT {REVIEW_COLS} FROM reviews WHERE change_id = ? ORDER BY rowid"), [change_id], review_row)?)
    }

    /// [`reviews`](Self::reviews) of several changes, by change.
    pub fn reviews_of(&self, change_ids: &[String]) -> Result<HashMap<String, Vec<Review>>> {
        let mut out: HashMap<String, Vec<Review>> = HashMap::new();
        for (list, args) in crate::change_reads::in_lists(change_ids) {
            for v in self.sql().query(&format!("SELECT {REVIEW_COLS} FROM reviews WHERE change_id IN ({list}) ORDER BY rowid"), args, review_row)? {
                out.entry(v.change.clone()).or_default().push(v);
            }
        }
        Ok(out)
    }

    /// The comment reviews of `change_ids` that start as a preview note or a reply to one
    /// ([`super::preview_note`]'s shapes) and aren't dismissed, in insertion order: one read for
    /// each 200 changes, so a list of previews counts its notes without a read per preview.
    pub fn preview_note_reviews(&self, change_ids: &[String]) -> Result<Vec<Review>> {
        use super::preview_note::{HEAD, REPLY};
        let mut out = Vec::new();
        for chunk in change_ids.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            out.extend(self.sql().query(
                &format!(
                    "SELECT {REVIEW_COLS} FROM reviews WHERE change_id IN ({marks}) AND dismissed_at IS NULL AND verdict = 'comment' \
                     AND (substr(body, 1, {}) = '{HEAD}' OR substr(body, 1, {}) = '{REPLY}') ORDER BY rowid",
                    HEAD.chars().count(),
                    REPLY.chars().count()
                ),
                chunk,
                review_row,
            )?);
        }
        Ok(out)
    }

    pub fn update_review(&self, id: &str, verdict: Option<Verdict>, body: Option<&str>) -> Result<()> {
        self.write(|c| {
            if let Some(v) = verdict {
                c.execute("UPDATE reviews SET verdict = ?, updated_at = ? WHERE id = ?", params![v.as_str(), now(), id])?;
            }
            if let Some(b) = body {
                c.execute("UPDATE reviews SET body = ?, updated_at = ? WHERE id = ?", params![b, now(), id])?;
            }
            Ok(())
        })
    }

    pub fn set_review_external(&self, id: &str, external_id: &str, url: Option<&str>) -> Result<()> {
        self.sql().execute(
            "UPDATE reviews SET external_id = ?, url = COALESCE(?, url), updated_at = ? WHERE id = ?",
            params![external_id, url, now(), id],
        )?;
        Ok(())
    }

    pub fn dismiss_review(&self, id: &str, by: &str, reason: &str) -> Result<bool> {
        let n = self.sql().execute(
            "UPDATE reviews SET dismissed_at = ?, dismissed_by = ?, dismiss_reason = ?, updated_at = ? WHERE id = ? AND dismissed_at IS NULL",
            params![now(), by, reason, now(), id],
        )?;
        Ok(n == 1)
    }

    // ── threads and comments ──

    pub fn insert_thread(&self, n: &NewThread) -> Result<()> {
        let t = now();
        self.sql().execute(
            "INSERT INTO review_threads (id, change_id, repo_id, review_id, path, side, original_line, original_start_line, \
             original_revision, line, start_line, revision, at, source, external_id, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                n.id,
                n.change_id,
                n.repo_id,
                n.review_id,
                n.path,
                n.side,
                n.line as i64,
                n.start_line as i64,
                n.revision as i64,
                n.line as i64,
                n.start_line as i64,
                n.revision as i64,
                n.at,
                n.source,
                n.external_id,
                t,
                t
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_comment(
        &self,
        id: &str,
        thread_id: &str,
        repo_id: &str,
        author: &Reviewer,
        body: &str,
        source: &str,
        external_id: Option<&str>,
        outside: bool,
        notify: Option<&[String]>,
    ) -> Result<()> {
        let t = now();
        self.write(|c| {
            c.execute(
                "INSERT INTO review_comments (id, thread_id, repo_id, author_kind, author_name, author_app, body, source, external_id, \
                 outside, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, thread_id, repo_id, author.kind.as_str(), author.name, author.app, body, source, external_id, outside as i64, t, t],
            )?;
            c.execute("UPDATE review_threads SET updated_at = ? WHERE id = ?", params![t, thread_id])?;
            // The people it reaches hear of it in its own write (the inbox): roll's own comments,
            // with the people they mention (`notify`); a host's synced ones pass none.
            if let Some(mentioned) = notify {
                crate::inbox::review_comment(c, thread_id, repo_id, author, id, mentioned)?;
            }
            Ok(())
        })
    }

    fn with_comments(&self, mut t: Thread) -> Result<Thread> {
        t.comments = self.sql().query(
            &format!("SELECT {COMMENT_COLS} FROM review_comments WHERE thread_id = ? AND deleted = 0 ORDER BY rowid"),
            [&t.id],
            comment_row,
        )?;
        Ok(t)
    }

    pub fn thread(&self, id: &str) -> Result<Option<Thread>> {
        let t = self.sql().query_row(&format!("SELECT {THREAD_COLS} FROM review_threads WHERE id = ?"), [id], thread_row).optional()?;
        t.map(|t| self.with_comments(t)).transpose()
    }

    pub fn thread_by_external(&self, repo_id: &str, source: &str, external_id: &str) -> Result<Option<Thread>> {
        let t = self
            .sql()
            .query_row(
                &format!("SELECT {THREAD_COLS} FROM review_threads WHERE repo_id = ? AND (source = ? OR source = 'roll') AND external_id = ?"),
                params![repo_id, source, external_id],
                thread_row,
            )
            .optional()?;
        t.map(|t| self.with_comments(t)).transpose()
    }

    pub fn threads(&self, change_id: &str) -> Result<Vec<Thread>> {
        let rows = self.sql().query(&format!("SELECT {THREAD_COLS} FROM review_threads WHERE change_id = ? ORDER BY rowid"), [change_id], thread_row)?;
        // A thread whose comments were all deleted is gone from the change.
        Ok(rows.into_iter().map(|t| self.with_comments(t)).collect::<Result<Vec<_>>>()?.into_iter().filter(|t| !t.comments.is_empty()).collect())
    }

    pub fn count_unresolved(&self, change_id: &str) -> Result<u64> {
        Ok(self.sql().query_row(
            // A thread whose comments are all deleted is gone (the threads' list leaves it out).
            "SELECT COUNT(*) FROM review_threads WHERE change_id = ? AND resolved_at IS NULL \
             AND EXISTS (SELECT 1 FROM review_comments rc WHERE rc.thread_id = review_threads.id AND rc.deleted = 0)",
            [change_id],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    /// [`count_unresolved`](Self::count_unresolved) of several changes, by change (none: 0).
    pub fn unresolved_of(&self, change_ids: &[String]) -> Result<HashMap<String, u64>> {
        let mut out = HashMap::new();
        for (list, args) in crate::change_reads::in_lists(change_ids) {
            out.extend(self.sql().query(
                &format!(
                    "SELECT change_id, COUNT(*) FROM review_threads WHERE change_id IN ({list}) AND resolved_at IS NULL \
                     AND EXISTS (SELECT 1 FROM review_comments rc WHERE rc.thread_id = review_threads.id AND rc.deleted = 0) GROUP BY change_id"
                ),
                args,
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )?);
        }
        Ok(out)
    }

    pub fn set_thread_resolved(&self, id: &str, by: Option<&str>) -> Result<()> {
        self.write(|c| Self::thread_resolved_in(c, id, by))
    }

    /// [`Db::set_thread_resolved`] inside a write (with whatever else must change with it).
    pub(crate) fn thread_resolved_in(c: &code_sql::Conn<'_>, id: &str, by: Option<&str>) -> code_sql::Result<()> {
        let t = now();
        match by {
            Some(by) => c.execute(
                "UPDATE review_threads SET resolved_at = COALESCE(resolved_at, ?), resolved_by = COALESCE(resolved_by, ?), updated_at = ? WHERE id = ?",
                params![t, by, t, id],
            )?,
            None => c.execute("UPDATE review_threads SET resolved_at = NULL, resolved_by = NULL, updated_at = ? WHERE id = ?", params![t, id])?,
        };
        Ok(())
    }

    /// Move a thread to new lines of `revision` (or mark it outdated).
    pub fn move_thread(&self, id: &str, lines: Option<(u64, u64)>, revision: u64, at: &str) -> Result<()> {
        let t = now();
        match lines {
            Some((start, end)) => self.sql().execute(
                "UPDATE review_threads SET start_line = ?, line = ?, revision = ?, at = ?, updated_at = ? WHERE id = ?",
                params![start as i64, end as i64, revision as i64, at, t, id],
            )?,
            None => self.sql().execute("UPDATE review_threads SET outdated = 1, updated_at = ? WHERE id = ?", params![t, id])?,
        };
        Ok(())
    }

    pub fn comment_by_external(&self, repo_id: &str, source: &str, external_id: &str) -> Result<Option<Comment>> {
        Ok(self
            .sql()
            .query_row(
                &format!("SELECT {COMMENT_COLS} FROM review_comments WHERE repo_id = ? AND (source = ? OR source = 'roll') AND external_id = ?"),
                params![repo_id, source, external_id],
                comment_row,
            )
            .optional()?)
    }

    pub fn comment_thread(&self, comment_id: &str) -> Result<Option<String>> {
        Ok(self.sql().query_row("SELECT thread_id FROM review_comments WHERE id = ?", [comment_id], |r| r.get(0)).optional()?)
    }

    pub fn set_comment_external(&self, id: &str, external_id: &str) -> Result<()> {
        self.sql().execute("UPDATE review_comments SET external_id = ? WHERE id = ?", params![external_id, id])?;
        Ok(())
    }

    pub fn set_thread_external(&self, id: &str, external_id: &str) -> Result<()> {
        self.sql().execute("UPDATE review_threads SET external_id = ? WHERE id = ?", params![external_id, id])?;
        Ok(())
    }

    /// A person's edit of their comment: its body, and outside from now on when they can't push
    /// now (MCP's lockdown withholds it), never the other way.
    pub fn edit_own_comment(&self, id: &str, body: &str, outside: bool) -> Result<()> {
        self.sql().execute(
            "UPDATE review_comments SET body = ?, updated_at = ?, outside = CASE WHEN ? THEN 1 ELSE outside END WHERE id = ?",
            params![body, now(), outside, id],
        )?;
        Ok(())
    }

    /// A person's delete of a comment, in one write with what follows: its text gone (a pasted
    /// secret goes with it), and the thread resolved by `by` when no comment of it is left.
    pub fn delete_own_comment(&self, id: &str, thread_id: &str, by: &str) -> Result<()> {
        self.write(|c| {
            c.execute("UPDATE review_comments SET deleted = 1, body = '', updated_at = ? WHERE id = ?", params![now(), id])?;
            let left: i64 = c.query_row("SELECT COUNT(*) FROM review_comments WHERE thread_id = ? AND deleted = 0", [thread_id], |r| r.get(0))?;
            if left == 0 {
                Self::thread_resolved_in(c, thread_id, Some(by))?;
            }
            Ok(())
        })
    }

    pub fn edit_comment(&self, id: &str, body: &str) -> Result<()> {
        self.sql().execute("UPDATE review_comments SET body = ?, updated_at = ? WHERE id = ?", params![body, now(), id])?;
        Ok(())
    }

    pub fn delete_comment(&self, id: &str) -> Result<()> {
        self.sql().execute("UPDATE review_comments SET deleted = 1, updated_at = ? WHERE id = ?", params![now(), id])?;
        Ok(())
    }

    // ── settings ──

    pub fn review_rules(&self, repo_id: &str) -> Result<Option<String>> {
        Ok(self.sql().query_row("SELECT rules FROM review_settings WHERE repo_id = ?", [repo_id], |r| r.get(0)).optional()?)
    }

    pub fn set_review_rules(&self, repo_id: &str, rules: &str) -> Result<()> {
        self.sql().execute(
            "INSERT INTO review_settings (repo_id, rules, updated_at) VALUES (?, ?, ?) \
             ON CONFLICT (repo_id) DO UPDATE SET rules = excluded.rules, updated_at = excluded.updated_at",
            params![repo_id, rules, now()],
        )?;
        Ok(())
    }

    // ── requests ──

    /// Ask `r` for a review of `head`; `tell` (the person asked, the repo, who asked) writes their
    /// inbox row in the same write.
    pub fn request_review(&self, change_id: &str, r: &Reviewer, head: &str, required: bool, tell: Option<(&str, &str, &str)>) -> Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO review_requests (change_id, reviewer_kind, reviewer_name, reviewer_app, head, required, requested_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (change_id, reviewer_kind, reviewer_name, reviewer_app, head) DO UPDATE SET \
                 required = CASE WHEN excluded.required > review_requests.required THEN excluded.required ELSE review_requests.required END, \
                 done_at = NULL, requested_at = excluded.requested_at",
                params![change_id, r.kind.as_str(), r.name, r.app.clone().unwrap_or_default(), head, required, now()],
            )?;
            if let Some((to, repo, by)) = tell
                && to != by
            {
                crate::inbox::put(c, to, "review_requested", "change", change_id, repo, by, None)?;
                // Subscribed to it from then on (GitHub's), unless they muted it.
                c.execute(
                    "INSERT INTO inbox_follows (owner_id, subject_kind, subject_id, at) SELECT ?, 'change', ?, ? \
                     WHERE NOT EXISTS (SELECT 1 FROM inbox_mutes WHERE owner_id = ? AND subject_kind = 'change' AND subject_id = ?) ON CONFLICT DO NOTHING",
                    params![to, change_id, now(), to, change_id],
                )?;
            }
            Ok(())
        })
    }

    /// A reviewer gave (or no longer owes) a review of `head` (every head when `None`).
    pub fn finish_review_requests(&self, change_id: &str, r: &Reviewer, head: Option<&str>) -> Result<()> {
        let t = now();
        let db = self.sql();
        match head {
            Some(h) => db.execute(
                "UPDATE review_requests SET done_at = ? WHERE change_id = ? AND reviewer_kind = ? AND lower(reviewer_name) = lower(?) \
                 AND reviewer_app = ? AND head = ? AND done_at IS NULL",
                params![t, change_id, r.kind.as_str(), r.name, r.app.clone().unwrap_or_default(), h],
            )?,
            None => db.execute(
                "UPDATE review_requests SET done_at = ? WHERE change_id = ? AND reviewer_kind = ? AND lower(reviewer_name) = lower(?) \
                 AND reviewer_app = ? AND done_at IS NULL",
                params![t, change_id, r.kind.as_str(), r.name, r.app.clone().unwrap_or_default()],
            )?,
        };
        Ok(())
    }

    /// Required reviews still owed for `head` (a deleted or disabled review app owes nothing:
    /// it can't review, and nobody else can clear its request).
    pub fn pending_reviews(&self, change_id: &str, head: &str) -> Result<Vec<Reviewer>> {
        Ok(self.sql().query(
            "SELECT reviewer_kind, reviewer_name, reviewer_app FROM review_requests \
             WHERE change_id = ? AND head = ? AND required = 1 AND done_at IS NULL \
             AND (reviewer_app = '' OR reviewer_app IN (SELECT id FROM review_apps WHERE active = 1)) ORDER BY rowid",
            params![change_id, head],
            |r| Ok(reviewer(r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    /// [`pending_reviews`](Self::pending_reviews) of several changes at every head, by change, each
    /// with the head it's for.
    pub fn pending_reviews_of(&self, change_ids: &[String]) -> Result<HashMap<String, Vec<(String, Reviewer)>>> {
        let mut out: HashMap<String, Vec<(String, Reviewer)>> = HashMap::new();
        for (list, args) in crate::change_reads::in_lists(change_ids) {
            let rows: Vec<(String, String, Reviewer)> = self.sql().query(
                &format!(
                    "SELECT reviewer_kind, reviewer_name, reviewer_app, change_id, head FROM review_requests \
                     WHERE change_id IN ({list}) AND required = 1 AND done_at IS NULL \
                     AND (reviewer_app = '' OR reviewer_app IN (SELECT id FROM review_apps WHERE active = 1)) ORDER BY rowid"
                ),
                args,
                |r| Ok((r.get(3)?, r.get(4)?, reviewer(r.get(0)?, r.get(1)?, r.get(2)?))),
            )?;
            for (id, head, who) in rows {
                out.entry(id).or_default().push((head, who));
            }
        }
        Ok(out)
    }

    /// Of `change_ids`, the open changes that ask person `reviewer` (a roll code owner's name) for
    /// a review of their current head and haven't had it, as [`Code::review_requests_for`] reads
    /// one person's: one read for each 200 changes, so a list of previews says which wait on its
    /// reader's review without a read per preview (roll previews' `for=me`).
    ///
    /// [`Code::review_requests_for`]: crate::Code::review_requests_for
    pub fn review_requests_of(&self, change_ids: &[String], reviewer: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for chunk in change_ids.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let args: Vec<&str> = std::iter::once(reviewer).chain(chunk.iter().map(String::as_str)).collect();
            out.extend(self.sql().query(
                &format!(
                    "SELECT DISTINCT rr.change_id FROM review_requests rr JOIN changes c ON c.id = rr.change_id \
                     WHERE rr.reviewer_kind = 'user' AND lower(rr.reviewer_name) = lower(?) AND rr.reviewer_app = '' AND rr.done_at IS NULL \
                     AND rr.head = c.head AND c.state IN ('open', 'queued', 'conflict') AND rr.change_id IN ({marks})"
                ),
                &args[..],
                |r| r.get::<_, String>(0),
            )?);
        }
        Ok(out)
    }

    // ── review apps ──

    pub fn insert_app(&self, a: &AppRow, token_hash: &str) -> Result<bool> {
        let (secret, sealed) = a.secret.columns();
        let (url, url_sealed) = a.webhook_url.columns();
        let n = self.sql().execute(
            "INSERT OR IGNORE INTO review_apps (id, owner_id, name, name_lower, webhook_url, url_sealed, events, repos, required, active, secret, \
             secret_sealed, token_hash, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                a.id,
                a.owner_id,
                a.name,
                a.name.to_ascii_lowercase(),
                url,
                url_sealed,
                serde_json::to_string(&a.events)?,
                serde_json::to_string(&a.repos)?,
                a.required,
                a.active,
                secret,
                sealed,
                token_hash,
                a.created_at,
                a.updated_at
            ],
        )?;
        Ok(n == 1)
    }

    /// Save an app's settings, its webhook URL only when the patch set it (`url`: what was read of
    /// it may be older than the row, which a reseal may have moved onto the current key since;
    /// roll-keyring's "Writing back what was read"); `false` when another app of its owner has the
    /// new name (or the app is gone).
    pub fn update_app(&self, a: &AppRow, url: bool) -> Result<bool> {
        let (name_lower, events, repos) = (a.name.to_ascii_lowercase(), serde_json::to_string(&a.events)?, serde_json::to_string(&a.repos)?);
        let (u, u_sealed) = a.webhook_url.columns();
        self.write(|c| {
            // Checked first rather than ignored: a failed statement ends a Postgres transaction.
            let taken = c
                .query_row(
                    "SELECT 1 FROM review_apps o WHERE o.name_lower = ? AND o.id <> ? \
                     AND o.owner_id = (SELECT owner_id FROM review_apps WHERE id = ?)",
                    params![name_lower, a.id, a.id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if taken {
                return Ok(false);
            }
            let at = now();
            let n = if url {
                c.execute(
                    "UPDATE review_apps SET name = ?, name_lower = ?, webhook_url = ?, url_sealed = ?, events = ?, repos = ?, required = ?, \
                     active = ?, updated_at = ? WHERE id = ?",
                    params![a.name, name_lower, u, u_sealed, events, repos, a.required, a.active, at, a.id],
                )?
            } else {
                c.execute(
                    "UPDATE review_apps SET name = ?, name_lower = ?, events = ?, repos = ?, required = ?, active = ?, updated_at = ? WHERE id = ?",
                    params![a.name, name_lower, events, repos, a.required, a.active, at, a.id],
                )?
            };
            Ok(n == 1)
        })
    }

    pub fn rotate_app(&self, id: &str, secret: &Kept, token_hash: &str) -> Result<()> {
        let (secret, sealed) = secret.columns();
        self.sql().execute(
            "UPDATE review_apps SET secret = ?, secret_sealed = ?, token_hash = ?, updated_at = ? WHERE id = ?",
            params![secret, sealed, token_hash, now(), id],
        )?;
        Ok(())
    }

    pub fn delete_app(&self, id: &str) -> Result<()> {
        self.write(|c| {
            c.execute("DELETE FROM review_apps WHERE id = ?", [id])?;
            c.execute("DELETE FROM review_deliveries WHERE app_id = ?", [id])?;
            Ok(())
        })
    }

    pub fn app(&self, id: &str) -> Result<Option<AppRow>> {
        Ok(self.sql().query_row(&format!("SELECT {APP_COLS} FROM review_apps WHERE id = ?"), [id], app_row).optional()?)
    }

    pub fn app_by_token(&self, token_hash: &str) -> Result<Option<AppRow>> {
        Ok(self.sql().query_row(&format!("SELECT {APP_COLS} FROM review_apps WHERE token_hash = ?"), [token_hash], app_row).optional()?)
    }

    pub fn apps(&self, owner_id: Option<&str>) -> Result<Vec<AppRow>> {
        Ok(match owner_id {
            Some(o) => self.sql().query(&format!("SELECT {APP_COLS} FROM review_apps WHERE owner_id = ? ORDER BY name_lower"), [o], app_row)?,
            None => self.sql().query(&format!("SELECT {APP_COLS} FROM review_apps ORDER BY name_lower"), (), app_row)?,
        })
    }

    // ── deliveries ──

    pub fn insert_delivery(&self, id: &str, app_id: &str, event: &str, payload: &str) -> Result<()> {
        self.sql().execute_waking("roll_deliveries", INSERT_DELIVERY, params![id, app_id, event, payload, code_store::now_ms(), now()])?;
        Ok(())
    }

    pub fn delivery(&self, id: &str) -> Result<Option<DeliveryRow>> {
        Ok(self.sql().query_row(&format!("SELECT {DELIVERY_COLS} FROM review_deliveries WHERE id = ?"), [id], delivery_row).optional()?)
    }

    pub fn deliveries(&self, app_id: &str, limit: usize) -> Result<Vec<DeliveryRow>> {
        Ok(self.sql().query(
            &format!("SELECT {DELIVERY_COLS} FROM review_deliveries WHERE app_id = ? ORDER BY rowid DESC LIMIT ?"),
            params![app_id, crate::db::limit(limit)],
            delivery_row,
        )?)
    }

    /// Pending deliveries due by `now_ms`, oldest first: to webhooks and review apps when
    /// `github` is false, to GitHub and other hosts (`gh_…`, `hs_…`, sent by each repo's owner)
    /// when it's true.
    pub fn due_deliveries(&self, now_ms: i64, limit: usize, github: bool) -> Result<Vec<DeliveryRow>> {
        let op = if github { "IN" } else { "NOT IN" };
        Ok(self.sql().query(
            &format!("SELECT {DELIVERY_COLS} FROM review_deliveries WHERE state = 'pending' AND next_at <= ? AND substr(app_id, 1, 3) {op} ('gh_', 'hs_') ORDER BY next_at, rowid LIMIT ?"),
            params![now_ms, crate::db::limit(limit)],
            delivery_row,
        )?)
    }

    /// When the next pending delivery is due. GitHub's count only from `after_ms` on when
    /// `github_after` is set: those due now belong to repos another node owns.
    pub fn next_delivery_at(&self, github_after: Option<i64>, shared: bool) -> Result<Option<i64>> {
        Ok(match github_after {
            None => self.sql().query_row("SELECT MIN(next_at) FROM review_deliveries WHERE state = 'pending'", (), |r| r.get(0))?,
            Some(after) if !shared => self.sql().query_row(
                "SELECT MIN(next_at) FROM review_deliveries WHERE state = 'pending' AND substr(app_id, 1, 3) IN ('gh_', 'hs_') AND next_at > ?",
                [after],
                |r| r.get(0),
            )?,
            Some(after) => self.sql().query_row(
                "SELECT MIN(next_at) FROM review_deliveries WHERE state = 'pending' AND (substr(app_id, 1, 3) NOT IN ('gh_', 'hs_') OR next_at > ?)",
                [after],
                |r| r.get(0),
            )?,
        })
    }

    /// Take a due delivery to send it, until `until_ms` (the database's clock); `false` if
    /// another sender (another node) took it first, or it changed since it was read as
    /// `next_at`. While claimed it's pending with `next_at = until_ms`, so it's due again (for
    /// any node) if the claimer never finishes it.
    pub fn claim_delivery(&self, id: &str, next_at: i64, until_ms: i64) -> Result<bool> {
        Ok(self.sql().execute(
            "UPDATE review_deliveries SET next_at = ? WHERE id = ? AND state = 'pending' AND next_at = ?",
            params![until_ms, id, next_at],
        )? == 1)
    }

    /// Give a claim back unsent: due again at `next_at`. `false` if the claim was gone.
    pub fn unclaim_delivery(&self, id: &str, claimed_until: i64, next_at: i64) -> Result<bool> {
        Ok(self.sql().execute_waking("roll_deliveries",
            "UPDATE review_deliveries SET next_at = ? WHERE id = ? AND state = 'pending' AND next_at = ?",
            params![next_at, id, claimed_until],
        )? == 1)
    }

    /// Record an attempt of a delivery claimed until `claimed_until`. `false` (nothing written)
    /// if the claim isn't held any more: it lapsed and another sender took it, or it was
    /// redelivered or deleted meanwhile.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_delivery(
        &self,
        id: &str,
        claimed_until: i64,
        state: &str,
        attempts: i64,
        next_at: i64,
        status: Option<i64>,
        error: Option<&str>,
        response: Option<&str>,
    ) -> Result<bool> {
        let delivered = (state == "delivered").then(now);
        Ok(self.sql().execute(
            "UPDATE review_deliveries SET state = ?, attempts = ?, next_at = ?, last_status = ?, last_error = ?, \
             delivered_at = COALESCE(?, delivered_at), last_response = ? WHERE id = ? AND state = 'pending' AND next_at = ?",
            params![state, attempts, next_at, status, error, delivered, response, id, claimed_until],
        )? == 1)
    }

    pub fn redeliver(&self, id: &str) -> Result<()> {
        self.sql().execute_waking("roll_deliveries",
            "UPDATE review_deliveries SET state = 'pending', next_at = ? WHERE id = ?",
            params![code_store::now_ms(), id],
        )?;
        Ok(())
    }
}
