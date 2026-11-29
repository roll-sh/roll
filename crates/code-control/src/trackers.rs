//! A preview note's issue in the team's tracker (docs/previews.md, "Feedback on the preview
//! page"; Marker.io's and Jam's two-way sync): the issues roll made from notes, kept by the
//! tracker's own id, and what the tracker said became of them.
//!
//! - **Linear** ([`crate::agents::linear::notes`]): roll makes the issue itself, as the owner's
//!   connection, and it is the note's work item (`work_items.source = linear#<issue id>`). Linear's
//!   signed webhook moving it to a completed or cancelled state finishes that work item, which is
//!   what resolves the note (`Code::works_closed_by_team`).
//! - **Jira** ([`jira`]): the note's automation makes the issue (the `webhook` step) and
//!   `jira.track` keeps what Jira answered; Jira's own signed webhook, into an automation's
//!   `webhook` trigger, says it's done through `jira.note_done`, and roll previews reads that
//!   ([`Code::notes_closed_by_tracker`]).
//!
//! An issue only counts when roll made it for a note, matched by the id kept here: never by a
//! title, a key someone typed or anyone's words. Nothing here un-resolves a note.

pub mod jira;

use crate::{Code, Result};
use code_sql::{Conn, OptionalExtension, params};
use std::sync::atomic::{AtomicBool, Ordering};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS note_issues (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    -- linear | jira
    tracker TEXT NOT NULL,
    -- Where the issue's id means something: Linear's workspace id, a Jira site's host.
    site TEXT NOT NULL,
    -- The tracker's own id for the issue (never its title, nor its key, which a move changes).
    issue_id TEXT NOT NULL,
    -- As people name it (ENG-12, PROJ-7), and where it's shown.
    key TEXT NOT NULL,
    url TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    -- The note (its review's id) and its change; NULL where the note's work item carries it.
    change_id TEXT,
    note TEXT,
    -- The note's work item in roll (Linear).
    work_id TEXT,
    -- When the tracker said it was done (unix ms), and what it said (completed | canceled | done).
    closed_at INTEGER,
    closed_as TEXT,
    -- roll previews resolved its note (or found none to resolve): not read again.
    told_at INTEGER,
    created_at INTEGER NOT NULL,
    UNIQUE (owner_id, tracker, site, issue_id)
);
CREATE INDEX IF NOT EXISTS note_issues_work ON note_issues (work_id);
CREATE INDEX IF NOT EXISTS note_issues_closed ON note_issues (closed_at);
"#;

pub const LINEAR: &str = "linear";
pub const JIRA: &str = "jira";

/// What this node knows of the trackers' closes.
#[derive(Default)]
pub struct Trackers {
    /// A tracker said an issue is done since roll previews last asked
    /// ([`Code::take_notes_closed`]): a nudge, never the record (the rows are).
    closed: AtomicBool,
}

/// An issue roll made from a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteIssue {
    pub id: String,
    pub key: String,
    pub url: String,
    pub repo_id: String,
    pub work_id: Option<String>,
    pub closed_at: Option<i64>,
}

pub(crate) struct NewIssue<'a> {
    pub owner_id: &'a str,
    pub tracker: &'a str,
    pub site: &'a str,
    pub issue_id: &'a str,
    pub key: &'a str,
    pub url: &'a str,
    pub repo_id: &'a str,
    pub change_id: Option<&'a str>,
    pub note: Option<&'a str>,
    pub work_id: Option<&'a str>,
}

/// Keep an issue roll made from a note, once (`false`: kept before).
pub(crate) fn record(db: &code_sql::Db, n: &NewIssue<'_>) -> code_sql::Result<bool> {
    let made = db.execute(
        "INSERT INTO note_issues (id, owner_id, tracker, site, issue_id, key, url, repo_id, change_id, note, work_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (owner_id, tracker, site, issue_id) DO NOTHING",
        params![crate::new_id("nis"), n.owner_id, n.tracker, n.site, n.issue_id, n.key, n.url, n.repo_id, n.change_id, n.note, n.work_id, code_sql::now_ms()],
    )?;
    Ok(made > 0)
}

/// The issue roll made from a note that `issue_id` is on `site`, if it's one.
pub(crate) fn find(c: &Conn<'_>, owner_id: &str, tracker: &str, site: &str, issue_id: &str) -> code_sql::Result<Option<NoteIssue>> {
    c.query_row(
        "SELECT id, key, url, repo_id, work_id, closed_at FROM note_issues WHERE owner_id = ? AND tracker = ? AND site = ? AND issue_id = ?",
        params![owner_id, tracker, site, issue_id],
        |r| Ok(NoteIssue { id: r.get(0)?, key: r.get(1)?, url: r.get(2)?, repo_id: r.get(3)?, work_id: r.get(4)?, closed_at: r.get(5)? }),
    )
    .optional()
}

/// The tracker said it's done (`said`: its own word for how). `false`: it was already.
pub(crate) fn close(c: &Conn<'_>, id: &str, said: &str) -> code_sql::Result<bool> {
    Ok(c.execute("UPDATE note_issues SET closed_at = ?, closed_as = ? WHERE id = ? AND closed_at IS NULL", params![code_sql::now_ms(), said, id])? > 0)
}

/// The tracker said it's open again. `false`: it wasn't closed.
pub(crate) fn reopen(c: &Conn<'_>, id: &str) -> code_sql::Result<bool> {
    Ok(c.execute("UPDATE note_issues SET closed_at = NULL, closed_as = NULL WHERE id = ? AND closed_at IS NOT NULL", [id])? > 0)
}

/// A note whose tracker issue the tracker said is done ([`Code::notes_closed_by_tracker`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedNote {
    /// The kept issue: what [`Code::note_closed_told`] takes.
    pub id: String,
    pub change: String,
    /// The note's review.
    pub note: String,
    /// "Jira issue PROJ-7".
    pub what: String,
}

impl Code {
    /// The notes whose own tracker issue (the one roll kept for the note) the tracker said is
    /// done, that roll previews hasn't been told of yet: the oldest 200. Only a tracker's signed
    /// delivery sets that state.
    pub fn notes_closed_by_tracker(&self) -> Result<Vec<ClosedNote>> {
        Ok(self.db.sql().query(
            "SELECT id, change_id, note, tracker, key FROM note_issues WHERE closed_at IS NOT NULL AND told_at IS NULL AND note IS NOT NULL AND change_id IS NOT NULL ORDER BY closed_at LIMIT 200",
            (),
            |r| {
                let (tracker, key): (String, String) = (r.get(3)?, r.get(4)?);
                let name = if tracker == JIRA { "Jira" } else { "Linear" };
                Ok(ClosedNote { id: r.get(0)?, change: r.get(1)?, note: r.get(2)?, what: format!("{name} issue {key}") })
            },
        )?)
    }

    /// roll previews resolved that note (or it's gone): it isn't answered again.
    pub fn note_closed_told(&self, id: &str) -> Result<()> {
        self.db.sql().execute("UPDATE note_issues SET told_at = ? WHERE id = ? AND told_at IS NULL", params![code_sql::now_ms(), id])?;
        Ok(())
    }

    /// Whether a tracker said an issue is done on this node since this was last asked.
    pub fn take_notes_closed(&self) -> bool {
        self.trackers.closed.swap(false, Ordering::Relaxed)
    }

    pub(crate) fn notes_closed(&self) {
        self.trackers.closed.store(true, Ordering::Relaxed);
    }
}
