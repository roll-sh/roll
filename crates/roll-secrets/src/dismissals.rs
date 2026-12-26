//! Dismissed findings (docs/secrets.md, "Dismissing a finding"): a person says why a finding on
//! Health isn't to fix (revoked elsewhere, a false positive, used in tests, won't fix), as GitHub's
//! secret scanning alerts are dismissed. The finding stays on Health, marked dismissed, and stops
//! counting: not in the badges, Home's "to fix", reminders or `roll secrets health`'s exit code.
//! Dismissing and reopening are audited (`health.dismiss`, `health.reopen`). A leak's dismissal
//! holds for the value that leaked only (its mark): another value found leaked is a new alert.

use crate::access::{Action, Caller, Scope};
use crate::health::Issue;
use crate::{Error, Result, Secrets, envs, names};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS finding_dismissals (
    project_id TEXT NOT NULL,
    issue TEXT NOT NULL,
    env TEXT NOT NULL,
    path TEXT NOT NULL,
    key TEXT NOT NULL,
    mark TEXT NOT NULL,
    reason TEXT NOT NULL,
    comment TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project_id, issue, env, path, key)
) WITHOUT ROWID;
";

/// Why a finding isn't to fix: GitHub secret scanning's reasons.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The credential was revoked where it was issued, so the leaked value no longer works.
    Revoked,
    FalsePositive,
    UsedInTests,
    WontFix,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::Revoked => "revoked",
            Reason::FalsePositive => "false_positive",
            Reason::UsedInTests => "used_in_tests",
            Reason::WontFix => "wont_fix",
        }
    }

    fn parse(s: &str) -> Option<Reason> {
        [Reason::Revoked, Reason::FalsePositive, Reason::UsedInTests, Reason::WontFix].into_iter().find(|r| r.as_str() == s)
    }
}

/// A finding's dismissal: why, who and when.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Dismissal {
    pub reason: Reason,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment: String,
    pub by: String,
    pub at: i64,
}

/// A finding, by what Health says of it: its issue, environment, folder and key, as listed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingRef {
    pub issue: Issue,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub key: String,
}

/// `POST …/health/dismiss`: the finding as [`FindingRef`] names it, and why.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dismiss {
    pub issue: Issue,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub key: String,
    pub reason: Reason,
    #[serde(default)]
    pub comment: String,
}

/// (issue, environment, folder, key) → the value's mark it was dismissed for, and the dismissal.
pub(crate) type Dismissed = HashMap<(String, String, String, String), (String, Dismissal)>;

/// The project's dismissals.
pub(crate) fn of(c: &Conn<'_>, project: &str) -> Result<Dismissed> {
    type Row = (String, String, String, String, String, String, String, String, i64);
    let rows: Vec<Row> =
        c.query("SELECT issue, env, path, key, mark, reason, comment, by, at FROM finding_dismissals WHERE project_id = ?", [project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
        })?;
    Ok(rows
        .into_iter()
        .filter_map(|(issue, env, path, key, mark, reason, comment, by, at)| Some(((issue, env, path, key), (mark, Dismissal { reason: Reason::parse(&reason)?, comment, by, at }))))
        .collect())
}

impl Secrets {
    /// Dismiss a finding the caller sees now, with a reason (`write` where it is; `admin` of the
    /// project for one with no environment). Audited as `health.dismiss`.
    pub fn dismiss_finding(&self, project: &str, d: &Dismiss, caller: &Caller) -> Result<Dismissal> {
        let f = &FindingRef { issue: d.issue, environment: d.environment.clone(), path: d.path.clone(), key: d.key.clone() };
        need(project, f, caller)?;
        names::message(&d.comment)?;
        if d.comment.chars().any(char::is_control) {
            return Err(Error::BadRequest("a dismissal's comment is one line".into()));
        }
        let listed = self.findings(project, caller, f.issue == Issue::Unreferenced, true)?;
        if !listed.iter().any(|x| x.issue == f.issue && x.environment == f.environment && x.path == f.path && x.key == f.key) {
            return Err(Error::NotFound(format!("no {} finding for {} in {}{} here", f.issue.as_str(), f.key, f.environment, if f.path.is_empty() { String::new() } else { format!(" {}", f.path) })));
        }
        let now = self.db.now_ms()?;
        let by = caller.did().to_string();
        let dismissal = Dismissal { reason: d.reason, comment: d.comment.clone(), by: by.clone(), at: now };
        self.db.write(|c| {
            // A leak's: for the value that leaked, so another value's leak opens again.
            let mark = if f.issue == Issue::Leaked {
                let env = envs::by_slug(c, project, &f.environment)?;
                crate::leak_alerts::open(c, project)?.into_iter().find(|a| a.env_id == env.id && a.path == f.path && a.key == f.key).map(|a| a.mark).ok_or_else(|| Error::NotFound(format!("{}'s leak is resolved", f.key)))?
            } else if f.issue == Issue::ResourceLeaked {
                // So is a resource's password.
                crate::leak_alerts::open_resources(c)?.into_iter().find(|l| l.key == f.key).map(|l| l.mark).ok_or_else(|| Error::NotFound(format!("{}'s leak is resolved", f.key)))?
            } else {
                String::new()
            };
            c.execute(
                "INSERT INTO finding_dismissals (project_id, issue, env, path, key, mark, reason, comment, by, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (project_id, issue, env, path, key) DO UPDATE SET mark = excluded.mark, reason = excluded.reason, comment = excluded.comment, by = excluded.by, at = excluded.at",
                params![project, f.issue.as_str(), f.environment, f.path, f.key, mark, d.reason.as_str(), d.comment, by, now],
            )?;
            let said = if d.comment.is_empty() { String::new() } else { format!(": {}", d.comment) };
            let summary = format!("{} finding on {} dismissed ({}){said}", f.issue.as_str(), f.key, d.reason.as_str());
            crate::audit::record(c, self.keys()?, project, caller, "health.dismiss", env_of(f), path_of(f), std::slice::from_ref(&f.key), &summary, now)
        })?;
        Ok(dismissal)
    }

    /// Take a finding's dismissal back: it counts again. Audited as `health.reopen`.
    pub fn reopen_finding(&self, project: &str, f: &FindingRef, caller: &Caller) -> Result<()> {
        need(project, f, caller)?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let had = c
                .query_row("SELECT 1 FROM finding_dismissals WHERE project_id = ? AND issue = ? AND env = ? AND path = ? AND key = ?", params![project, f.issue.as_str(), f.environment, f.path, f.key], |r| r.get::<_, i64>(0))
                .optional()?;
            if had.is_none() {
                return Err(Error::NotFound(format!("no dismissed {} finding for {}", f.issue.as_str(), f.key)));
            }
            c.execute("DELETE FROM finding_dismissals WHERE project_id = ? AND issue = ? AND env = ? AND path = ? AND key = ?", params![project, f.issue.as_str(), f.environment, f.path, f.key])?;
            let summary = format!("{} finding on {} reopened", f.issue.as_str(), f.key);
            crate::audit::record(c, self.keys()?, project, caller, "health.reopen", env_of(f), path_of(f), std::slice::from_ref(&f.key), &summary, now)
        })
    }
}

/// Who may dismiss a finding: a writer where it is, or the project's admin for one with no
/// environment (a registration's, a repository's).
fn need(project: &str, f: &FindingRef, caller: &Caller) -> Result<()> {
    if f.environment.is_empty() || f.environment.contains('/') {
        return caller.need(Action::Admin, &Scope::project(project));
    }
    let path = if f.path.starts_with('/') { f.path.as_str() } else { "/" };
    caller.need(Action::Write, &Scope::at(project, &f.environment, path))
}

fn env_of(f: &FindingRef) -> Option<&str> {
    (!f.environment.is_empty()).then_some(f.environment.as_str())
}

fn path_of(f: &FindingRef) -> Option<&str> {
    (!f.environment.is_empty() && f.path.starts_with('/')).then_some(f.path.as_str())
}
