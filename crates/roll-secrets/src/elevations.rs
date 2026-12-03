//! A person's time-boxed elevation in the project's tamper-evident chain (docs/members-v1-1.md,
//! "Audit"; docs/secrets.md, "Time-boxed elevation for people"). roll-access decides elevations;
//! rolld tells roll secrets each start and end from roll-access's outbox, and every read and write
//! made under one already names its approval (`Caller::approval`).

use crate::{Caller, Result, Secrets, audit};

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
        let until = chrono::DateTime::from_timestamp_millis(e.until).map_or_else(|| e.until.to_string(), |t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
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
        self.db.write(|c| audit::record(c, self.keys()?, e.project, &caller, action, e.environment, None, &[], &summary, now))?;
        if e.ended.is_some() {
            self.member_changed(e.project, e.user)?;
        }
        Ok(())
    }
}
