//! An upstream's recorded calls (docs/mcp.md, "Recording an upstream's calls"), like Teleport's
//! recorded MCP sessions: off until whoever manages the upstream turns it on, then each call of its
//! tools, prompts and resources is kept as one record for its retention.
//!
//! - **What's in the clear** is what a list shows: who called (grant, person), what (kind, name,
//!   method), how it went, how long it took, the id of its audit row, and its size. What it sent
//!   and what it answered are one value, sealed by roll-mcp's gateway with `ROLL_SECRET_KEY`,
//!   bound to the upstream and the record ([`bound`]): it opens as no other record's, nor as an
//!   upstream's credential. Nothing here opens it.
//! - **Sensitive data, by kind.** A record keeps what the call's sensitive-data detectors found in
//!   what it sent and what it answered as kinds and counts ([`Recording::sensitive`]), in the
//!   clear beside the rest of what a list shows: never a value or where it was. A record written
//!   before they were kept, or of a call made with a person's own sign-in, has none.
//! - **Bounded.** A record's content is cut by the gateway to [`CONTENT_MAX`]; an upstream's
//!   records together stay under [`TOTAL_MAX`], the oldest going first, in the write that adds one.
//! - **A call that was stopped** before it was sent (over a limit, no sign-in at the upstream, a
//!   tool that's held) is a record with no content. The gateway counts the same stop of the same
//!   caller on that record for an hour ([`Recording::times`], [`Access::add_stopped`]), so a caller
//!   that keeps asking fills no list and pushes no other record out.
//! - **Retention.** Each record expires [`Recording::expires_at`] (its time and the upstream's
//!   retention then; a change of retention moves every record's); an expired one is never
//!   answered, and the hourly prune deletes it (`Store::prune`).
//! - **Not the audit log.** Records aren't audit rows and the chain never holds them: a record
//!   names its call's row by id ([`roll_auth::AuditRow`]). Turning recording on or off, and every
//!   read of a record's content, are audit rows of their own.

use crate::{Access, Error, Result, new_id};
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mcp_upstream_recordings (
    id TEXT PRIMARY KEY,
    upstream_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    method TEXT NOT NULL,
    grant_id TEXT,
    user_id TEXT,
    by_operator INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    status INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    audit_id TEXT,
    -- The sealed content's length: what counts toward the upstream's total.
    bytes INTEGER NOT NULL,
    -- How many bytes of the content were cut to fit (0: none).
    cut_bytes INTEGER NOT NULL,
    sealed TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS mcp_upstream_recordings_at ON mcp_upstream_recordings (upstream_id, at);
CREATE INDEX IF NOT EXISTS mcp_upstream_recordings_expires ON mcp_upstream_recordings (expires_at);
";

/// Columns that came after the table: added where it's older.
pub(crate) fn migrate(db: &code_sql::Db) -> code_sql::Result<()> {
    // What the call's detectors found, `{kind: count}` as JSON ([`Recording::sensitive`]): NULL
    // for a record kept before it was, or of a person's own call.
    db.add_column("mcp_upstream_recordings", "sensitive", "TEXT")?;
    // Only for a call stopped before it was sent: how many times, and when first.
    db.add_column("mcp_upstream_recordings", "times", "INTEGER")?;
    db.add_column("mcp_upstream_recordings", "first_at", "INTEGER")
}

/// What a record holds of a call's arguments and answer, at most (the gateway cuts to it).
pub const CONTENT_MAX: usize = 256 << 10;
/// What an upstream's records hold together, at most: past it the oldest go.
pub const TOTAL_MAX: i64 = 1 << 30;
/// How long a record is kept, in days: by default, and at most.
pub const RETENTION_DEFAULT: u32 = 30;
pub const RETENTION_MAX: u32 = 365;
/// Records a list answers at once, at most.
pub const LIST_MAX: usize = 200;
const DAY_MS: i64 = 24 * 3600 * 1000;

/// What a record's content is sealed to: its upstream and its own id.
pub fn bound(upstream: &str, record: &str) -> String {
    format!("{upstream}\nrecording\n{record}")
}

/// A new record's id.
pub fn new_record_id() -> String {
    new_id("rec")
}

/// An upstream's recording as answers show it: on, kept this many days, since when and by whom.
#[derive(Clone, Debug, Serialize)]
pub struct RecordingView {
    pub retention_days: u32,
    pub set_at: i64,
    pub set_by: String,
}

/// One record, as a list shows it: never its content.
#[derive(Clone, Debug, Serialize)]
pub struct Recording {
    pub id: String,
    pub upstream: String,
    pub at: i64,
    pub expires_at: i64,
    /// `tool`, `prompt` or `resource`.
    pub kind: String,
    /// The tool's, prompt's or resource's own name at the upstream.
    pub name: String,
    /// `tools/call`, `prompts/get`, `completion/complete` or `resources/read`.
    pub method: String,
    pub caller: Caller,
    /// How it went: `answered`, `tool_error`, or the refusal's code (`hook_denied`, …).
    pub outcome: String,
    pub status: u16,
    pub duration_ms: i64,
    /// Its call's audit row (`aud_…`), when one was written for it.
    pub audit: Option<String>,
    /// Who approved it, for a call that waited for a person: as its approval says.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub approved_by: Vec<String>,
    /// The sealed content's size.
    pub bytes: i64,
    /// Bytes of the content cut to fit [`CONTENT_MAX`].
    pub cut_bytes: i64,
    /// What the call's sensitive-data detectors found in what it sent and what it answered
    /// together, `{kind: count}` (`{}`: nothing): kinds and counts, never a value. Left out for a
    /// record kept before they were, and for a call made with a person's own sign-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<BTreeMap<String, u64>>,
    /// How many calls this is, when they were stopped before being sent: since `first_at`, the
    /// last one `at`. Left out for a call that was sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub times: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq, Hash)]
pub struct Caller {
    pub grant: Option<String>,
    pub person: Option<String>,
    pub operator: bool,
}

/// A record to keep: its id (what its content was sealed to) and everything but its expiry,
/// which the upstream's retention decides when it's written.
pub struct NewRecording<'a> {
    pub id: &'a str,
    pub upstream: &'a str,
    pub at: i64,
    pub kind: &'a str,
    pub name: &'a str,
    pub method: &'a str,
    pub caller: &'a Caller,
    pub outcome: &'a str,
    pub status: u16,
    pub duration_ms: i64,
    pub audit: Option<&'a str>,
    pub cut_bytes: i64,
    pub sensitive: Option<&'a BTreeMap<String, u64>>,
    /// For calls stopped before they were sent: how many, and when the first was.
    pub stopped: Option<(i64, i64)>,
    pub sealed: &'a str,
}

/// The same stop, `times` more, to count on its record `id`: the last one's time, status and row.
pub struct StoppedAgain<'a> {
    pub id: &'a str,
    pub upstream: &'a str,
    pub times: i64,
    pub at: i64,
    pub status: u16,
    pub duration_ms: i64,
    pub audit: Option<&'a str>,
}

/// Whose records a list answers: everyone's, or one caller's own (a grant, or a person whichever
/// token of theirs called).
pub enum Whose<'a> {
    All,
    Own { grant: Option<&'a str>, person: Option<&'a str> },
}

const COLUMNS: &str = "id, upstream_id, at, expires_at, kind, name, method, grant_id, user_id, by_operator, outcome, status, duration_ms, audit_id, bytes, cut_bytes, sensitive, times, first_at";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Recording> {
    Ok(Recording {
        id: r.get(0)?,
        upstream: r.get(1)?,
        at: r.get(2)?,
        expires_at: r.get(3)?,
        kind: r.get(4)?,
        name: r.get(5)?,
        method: r.get(6)?,
        caller: Caller { grant: r.get(7)?, person: r.get(8)?, operator: r.get::<_, i64>(9)? != 0 },
        outcome: r.get(10)?,
        status: r.get::<_, i64>(11)?.clamp(0, 999) as u16,
        duration_ms: r.get(12)?,
        audit: r.get(13)?,
        approved_by: Vec::new(),
        bytes: r.get(14)?,
        cut_bytes: r.get(15)?,
        sensitive: r.get::<_, Option<String>>(16)?.and_then(|s| serde_json::from_str(&s).ok()),
        times: r.get(17)?,
        first_at: r.get(18)?,
    })
}

/// Why `days` can't be a retention, if it can't.
pub fn retention_problem(days: u32) -> Option<String> {
    (!(1..=RETENTION_MAX).contains(&days)).then(|| format!("retention_days is a whole number of days from 1 to {RETENTION_MAX}"))
}

impl Access {
    /// Turn an upstream's recording on, kept `days` (`Some`), or off (`None`), by id: the
    /// upstream as it is then. Turning it on again with another retention moves every record's
    /// expiry to match; turning it off records nothing more, and what was kept stays until it
    /// expires. Audited (`mcp.recording.on` / `off`).
    pub fn set_recording(&self, id: &str, days: Option<u32>, by: &str) -> Result<crate::upstreams::Upstream> {
        if let Some(why) = days.and_then(retention_problem) {
            return Err(Error::BadRequest(why));
        }
        let now = self.store.db.now_ms()?;
        let n = self.store.db.write(|c| {
            let n = match days {
                Some(d) => {
                    let n = c.execute("UPDATE mcp_upstreams SET rec_days = ?, rec_at = ?, rec_by = ? WHERE id = ?", params![i64::from(d), now, by, id])?;
                    c.execute("UPDATE mcp_upstream_recordings SET expires_at = at + ? WHERE upstream_id = ?", params![i64::from(d) * DAY_MS, id])?;
                    n
                }
                None => c.execute("UPDATE mcp_upstreams SET rec_days = NULL, rec_at = NULL, rec_by = NULL WHERE id = ?", [id])?,
            };
            Ok::<_, Error>(n)
        })?;
        if n == 0 {
            return Err(Error::NotFound(format!("no upstream {id}")));
        }
        let what = if days.is_some() { "on" } else { "off" };
        self.recording_event(&format!("mcp.recording.{what}"), id, None, by, serde_json::json!({ "retention_days": days }));
        self.upstream(id)?.ok_or_else(|| Error::NotFound(format!("no upstream {id}")))
    }

    /// Keep one record, if the upstream still records (read in the same write, so a recording
    /// turned off keeps nothing more), expiring after its retention; then the oldest of its
    /// records go until they hold at most [`TOTAL_MAX`]. Whether it was kept.
    pub fn keep_recording(&self, r: &NewRecording<'_>) -> Result<bool> {
        let bytes = r.sealed.len() as i64;
        let sensitive = r.sensitive.map(|s| serde_json::json!(s).to_string());
        self.store.db.write(|c| {
            let days: Option<Option<i64>> = c.query_row("SELECT rec_days FROM mcp_upstreams WHERE id = ?", [r.upstream], |x| x.get(0)).optional()?;
            let Some(Some(days)) = days else { return Ok::<_, Error>(false) };
            c.execute(
                &format!("INSERT INTO mcp_upstream_recordings ({COLUMNS}, sealed) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
                params![
                    r.id,
                    r.upstream,
                    r.at,
                    r.at + days * DAY_MS,
                    r.kind,
                    r.name,
                    r.method,
                    r.caller.grant,
                    r.caller.person,
                    i64::from(r.caller.operator),
                    r.outcome,
                    i64::from(r.status),
                    r.duration_ms,
                    r.audit,
                    bytes,
                    r.cut_bytes,
                    sensitive,
                    r.stopped.map(|s| s.0),
                    r.stopped.map(|s| s.1),
                    r.sealed
                ],
            )?;
            // The oldest go first, a page at a time, until the rest fit.
            let mut total: i64 = c.query_row("SELECT COALESCE(SUM(bytes), 0) FROM mcp_upstream_recordings WHERE upstream_id = ?", [r.upstream], |x| x.get(0))?;
            while total > TOTAL_MAX {
                let oldest: Vec<(String, i64)> = c.query("SELECT id, bytes FROM mcp_upstream_recordings WHERE upstream_id = ? ORDER BY at, id LIMIT 100", [r.upstream], |x| Ok((x.get(0)?, x.get(1)?)))?;
                if oldest.is_empty() {
                    break;
                }
                for (id, b) in oldest {
                    if total <= TOTAL_MAX {
                        break;
                    }
                    c.execute("DELETE FROM mcp_upstream_recordings WHERE id = ?", [&id])?;
                    total -= b;
                }
            }
            Ok(true)
        })
    }

    /// Count stopped calls on their records, in one write; answers which of `all` have none any
    /// more (or are of an upstream that stopped recording). Each record is one server's, which
    /// adds to it itself, so nothing here has to be kept from changing meanwhile.
    pub fn add_stopped(&self, all: &[StoppedAgain<'_>]) -> Result<Vec<usize>> {
        self.store.db.write_with(code_sql::Isolation::ReadCommitted, |c| {
            let mut gone = Vec::new();
            for (i, r) in all.iter().enumerate() {
                let days: Option<Option<i64>> = c.query_row("SELECT rec_days FROM mcp_upstreams WHERE id = ?", [r.upstream], |x| x.get(0)).optional()?;
                let n = match days.flatten() {
                    Some(days) => c.execute(
                        "UPDATE mcp_upstream_recordings SET times = times + ?, at = ?, expires_at = ?, status = ?, duration_ms = ?, audit_id = ? WHERE id = ?",
                        params![r.times, r.at, r.at + days * DAY_MS, i64::from(r.status), r.duration_ms, r.audit, r.id],
                    )?,
                    None => 0,
                };
                if n == 0 {
                    gone.push(i);
                }
            }
            Ok::<_, Error>(gone)
        })
    }

    /// An upstream's records that haven't expired, newest first: `limit` of them (at most
    /// [`LIST_MAX`]) from before `before` (a time, unix ms), `whose` they are.
    pub fn recordings(&self, upstream: &str, whose: Whose<'_>, before: Option<i64>, limit: usize) -> Result<Vec<Recording>> {
        let now = self.store.db.now_ms()?;
        let limit = limit.clamp(1, LIST_MAX) as i64;
        let before = before.unwrap_or(i64::MAX);
        let mut found = self.store.db.read(|c| match whose {
            Whose::All => c.query(&format!("SELECT {COLUMNS} FROM mcp_upstream_recordings WHERE upstream_id = ? AND expires_at > ? AND at < ? ORDER BY at DESC, id DESC LIMIT ?"), params![upstream, now, before, limit], row),
            Whose::Own { grant, person } => c.query(
                &format!("SELECT {COLUMNS} FROM mcp_upstream_recordings WHERE upstream_id = ? AND expires_at > ? AND at < ? AND ((grant_id IS NOT NULL AND grant_id = ?) OR (user_id IS NOT NULL AND user_id = ?)) ORDER BY at DESC, id DESC LIMIT ?"),
                params![upstream, now, before, grant, person, limit],
                row,
            ),
        })?;
        self.say_who_approved(&mut found)?;
        Ok(found)
    }

    /// Who approved each of `all` that waited for a person, by its audit row's approval.
    fn say_who_approved(&self, all: &mut [Recording]) -> Result<()> {
        let rows: Vec<code_sql::Value> = all.iter().filter_map(|r| r.audit.clone()).map(code_sql::Value::Text).collect();
        if rows.is_empty() {
            return Ok(());
        }
        let marks = vec!["?"; rows.len()].join(", ");
        let said: Vec<(String, Option<String>, Option<String>)> = self.store.db.read(|c| {
            c.query(&format!("SELECT a.id, p.approved_by, p.decided_by FROM audit a JOIN approvals p ON p.id = a.approval WHERE a.id IN ({marks})"), rows.as_slice(), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        })?;
        for (row, approved, decided) in said {
            let by: Vec<String> = approved.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            if let Some(r) = all.iter_mut().find(|r| r.audit.as_deref() == Some(row.as_str())) {
                // Approvals from before the list was kept name one.
                r.approved_by = if by.is_empty() { decided.into_iter().collect() } else { by };
            }
        }
        Ok(())
    }

    /// One record of an upstream that hasn't expired, and its sealed content.
    pub fn recording(&self, upstream: &str, id: &str) -> Result<Option<(Recording, String)>> {
        let now = self.store.db.now_ms()?;
        let mut found = self.store.db.read(|c| {
            c.query_row(&format!("SELECT {COLUMNS}, sealed FROM mcp_upstream_recordings WHERE upstream_id = ? AND id = ? AND expires_at > ?"), params![upstream, id, now], |r| Ok((row(r)?, r.get(19)?))).optional()
        })?;
        if let Some((r, _)) = &mut found {
            self.say_who_approved(std::slice::from_mut(r))?;
        }
        Ok(found)
    }

    /// Expired records, deleted: how many (the hourly prune's; anything may call it).
    pub fn sweep_recordings(&self) -> Result<usize> {
        let now = self.store.db.now_ms()?;
        self.store.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM mcp_upstream_recordings WHERE expires_at <= ?", [now])?))
    }

    /// A read of one record's content, in the audit log (`mcp.recording.read`): who read which
    /// record of which upstream. Never the content.
    pub fn recording_read(&self, upstream: &str, record: &str, by: &Caller) {
        let who = by.person.clone().or_else(|| by.grant.clone()).unwrap_or_else(|| "operator".into());
        let mut e = self.recording_row("mcp.recording.read", upstream, Some(record), &who, serde_json::json!({ "record": record }));
        e.grant_id = by.grant.clone();
        e.user = by.person.clone();
        e.action = Some("reveal".into());
        e.decision = "read".into();
        self.store.audit(&e);
    }

    fn recording_event(&self, route: &str, upstream: &str, record: Option<&str>, by: &str, detail: serde_json::Value) {
        let e = self.recording_row(route, upstream, record, by, detail);
        self.store.audit(&e);
    }

    /// An audit row of a change to an upstream's settings (source `gateway`, decision `changed`).
    pub(crate) fn recording_row(&self, route: &str, upstream: &str, record: Option<&str>, by: &str, detail: serde_json::Value) -> crate::store::AuditEvent {
        let mut args = serde_json::json!({ "by": by });
        if let (Some(a), Some(d)) = (args.as_object_mut(), detail.as_object()) {
            a.extend(d.clone());
        }
        crate::store::AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: Some(by.to_string()).filter(|b| b.starts_with("tok_")),
            grant_name: None,
            source: "gateway".into(),
            tool: None,
            method: "-".into(),
            route: route.to_string(),
            product: Some("mcp".into()),
            action: Some("admin".into()),
            resource: Some(match record {
                Some(r) => format!("{upstream}/{r}"),
                None => upstream.to_string(),
            }),
            decision: "changed".into(),
            approval: None,
            status: 200,
            args: Some(args),
            ip: None,
            duration_ms: 0,
            client: None,
            user: Some(by.to_string()).filter(|b| b.starts_with("usr_")),
            connection: None,
            rule: None,
            outcome: None,
        }
    }
}
