//! A person's time-boxed elevation in the project's tamper-evident chain (docs/members-v1-1.md,
//! "Audit"; docs/secrets.md, "Time-boxed elevation for people"). roll-access decides elevations;
//! rolld tells roll secrets each start and end from roll-access's outbox, and every read and write
//! made under one already names its approval (`Caller::approval`).

use crate::{Caller, Result, Secrets, audit};
use code_sql::params;

/// Each elevation's start and end chained so far, by its approval and the event: what makes telling
/// one twice write one row.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS elevation_chained (
    approval TEXT NOT NULL,
    event TEXT NOT NULL,
    project_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (approval, event)
) WITHOUT ROWID;
";

/// An elevation's start or end, as roll-access tells it.
#[derive(Clone, Debug)]
pub struct ElevationChange<'a> {
    /// The approval's `apr_…`.
    pub id: &'a str,
    pub user: &'a str,
    pub project: &'a str,
    pub role: &'a str,
    pub environment: Option<&'a str>,
    pub reason: &'a str,
    pub approved_by: &'a [String],
    pub until: i64,
    /// `None`: it started.
    pub ended: Option<Ended<'a>>,
}

#[derive(Clone, Debug)]
pub struct Ended<'a> {
    /// Who ended it early (`None`: its time was up).
    pub by: Option<&'a str>,
    pub why: Option<&'a str>,
}

impl Secrets {
    /// Record an elevation's start (`elevation.start`) or end (`elevation.end`) in `project`'s chain:
    /// who asked, who approved, the role, the environment, until when and why (never a value). An
    /// end also re-checks what the person made, as a membership change does. A project roll
    /// secrets doesn't hold is nothing to record.
    pub fn elevation_changed(&self, e: &ElevationChange<'_>) -> Result<()> {
        if self.project(e.project).is_err() {
            return Ok(());
        }
        let at = e.environment.map(|env| format!(" in {env}")).unwrap_or_default();
        let until = crate::deleted::utc(e.until);
        let reason: String = e.reason.chars().filter(|c| !c.is_control()).take(500).collect();
        let (action, summary) = match &e.ended {
            None => ("elevation.start", format!("{} elevated to {}{at} until {until} ({}), approved by {}: {reason}", e.user, e.role, e.id, e.approved_by.join(", "))),
            Some(end) => (
                "elevation.end",
                format!("{}'s elevation to {}{at} ended ({}){}{}", e.user, e.role, e.id, end.by.map(|b| format!(" by {b}")).unwrap_or_default(), end.why.map(|w| format!(": {}", w.chars().filter(|c| !c.is_control()).take(500).collect::<String>())).unwrap_or_else(|| ": its time was up".into())),
            ),
        };
        let caller = Caller::consumer("roll:elevations");
        let now = self.db.now_ms()?;
        // Told at least once (roll-access's outbox): a row already chained for this elevation's
        // start or end isn't written twice. Keyed by the elevation and the event, claimed in the
        // same write as the row: never matched on audit text, which a requester writes (a reason,
        // an end's note).
        self.db.write(|c| {
            let new = c.execute("INSERT INTO elevation_chained (approval, event, project_id, at) VALUES (?, ?, ?, ?) ON CONFLICT (approval, event) DO NOTHING", params![e.id, action, e.project, now])? > 0;
            if !new {
                return Ok(());
            }
            audit::record(c, self.keys()?, e.project, &caller, action, e.environment, None, &[], &summary, now)
        })?;
        if e.ended.is_some() {
            self.member_changed(e.project, e.user)?;
        }
        Ok(())
    }
}
