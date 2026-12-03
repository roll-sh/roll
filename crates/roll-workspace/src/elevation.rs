//! A project's time-boxed elevation policy (docs/members-v1-1.md, "The project's policy"): whether
//! its members may ask for more for a while, who approves, how many, and for how long. It's stored
//! with the project (`projects.elevation`), so it moves to `deleted_projects` with the project and
//! comes back with it. roll-access holds the elevations themselves and decides them.

use crate::members::record;
use crate::{Actor, Error, Result, Workspace, owner_of};
use code_sql::{OptionalExtension, params};
use roll_auth::roles::{Role, decisions};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The lengths a person may ask for, and what each is in milliseconds.
pub const LENGTHS: &[(&str, i64)] = &[("15m", 15 * 60_000), ("1h", 3_600_000), ("4h", 4 * 3_600_000), ("8h", 8 * 3_600_000), ("1d", 24 * 3_600_000)];

/// The milliseconds of one of [`LENGTHS`].
pub fn length_ms(name: &str) -> Option<i64> {
    LENGTHS.iter().find(|(n, _)| *n == name).map(|(_, ms)| *ms)
}

/// At most this many approvers in a policy.
pub const APPROVERS_MAX: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElevationPolicy {
    /// Off until a project admin turns it on (D13).
    #[serde(default)]
    pub enabled: bool,
    /// Approvals an elevation needs (1–10).
    #[serde(default = "approvals")]
    pub approvals: u8,
    /// Approvals when it reaches a protected environment, or names none (1–10; D14).
    #[serde(default = "protected_approvals")]
    pub protected_approvals: u8,
    /// Who approves: `role:admin`, `role:owner`, `group:grp_…`, `usr_…`.
    #[serde(default = "approvers")]
    pub approvers: Vec<String>,
    /// The longest elevation (one of [`LENGTHS`]; D17).
    #[serde(default = "max_for")]
    pub max_for: String,
    /// What may be asked for: `developer`, `admin` (never `owner`).
    #[serde(default = "elevation_roles")]
    pub roles: Vec<Role>,
}

fn approvals() -> u8 {
    decisions::ELEVATION_APPROVALS
}
fn protected_approvals() -> u8 {
    decisions::ELEVATION_PROTECTED_APPROVALS
}
fn approvers() -> Vec<String> {
    vec!["role:admin".into(), "role:owner".into()]
}
fn max_for() -> String {
    LENGTHS.iter().find(|(_, ms)| *ms == decisions::ELEVATION_DEFAULT_MAX_MS).map_or("8h", |(n, _)| n).to_string()
}
/// The roles an elevation may be to: never `owner`.
pub const ROLES: &[Role] = &[Role::Developer, Role::Admin];

fn elevation_roles() -> Vec<Role> {
    ROLES.to_vec()
}

impl Default for ElevationPolicy {
    fn default() -> Self {
        ElevationPolicy { enabled: decisions::ELEVATION_BY_DEFAULT, approvals: approvals(), protected_approvals: protected_approvals(), approvers: approvers(), max_for: max_for(), roles: elevation_roles() }
    }
}

impl ElevationPolicy {
    /// What's wrong with it (a 400), if anything.
    pub fn problems(&self) -> Option<String> {
        if !(1..=10).contains(&self.approvals) || !(1..=10).contains(&self.protected_approvals) {
            return Some("approvals and protected_approvals are 1 to 10".into());
        }
        if self.approvers.is_empty() || self.approvers.len() > APPROVERS_MAX {
            return Some(format!("approvers are 1 to {APPROVERS_MAX} entries"));
        }
        if let Some(bad) = self.approvers.iter().find(|a| !approver_ok(a)) {
            return Some(format!("approver {bad:?} isn't role:admin, role:owner, group:grp_… or usr_…"));
        }
        if length_ms(&self.max_for).is_none_or(|ms| ms > decisions::ELEVATION_MAX_MS) {
            return Some(format!("max_for is one of {}", LENGTHS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")));
        }
        if self.roles.is_empty() || self.roles.iter().any(|r| !ROLES.contains(r)) {
            return Some("roles are developer and admin: an elevation is never to owner".into());
        }
        None
    }

    /// The longest elevation it allows, in milliseconds.
    pub fn max_ms(&self) -> i64 {
        length_ms(&self.max_for).unwrap_or(decisions::ELEVATION_DEFAULT_MAX_MS)
    }
}

fn approver_ok(a: &str) -> bool {
    let id = |rest: &str| !rest.is_empty() && rest.len() <= 40 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    matches!(a, "role:admin" | "role:owner") || a.strip_prefix("group:grp_").is_some_and(id) || a.strip_prefix("usr_").is_some_and(id)
}

impl Workspace {
    /// `project`'s elevation policy (the default, off, when it has none), as `scope` sees it.
    pub fn elevation_policy(&self, scope: crate::Scope<'_>, project: &str) -> Result<ElevationPolicy> {
        self.db.read(|c| {
            owner_of(c, scope, project)?;
            policy_of(c, project)
        })
    }

    /// Set `project`'s elevation policy: a project admin's (the gate decided it, with their standing
    /// rules: an elevation has no workspace rule), checked again here.
    pub fn set_elevation_policy(&self, actor: &Actor, project: &str, policy: &ElevationPolicy) -> Result<ElevationPolicy> {
        if let Some(why) = policy.problems() {
            return Err(Error::BadRequest(why));
        }
        if !actor.manages(project) {
            return Err(Error::Forbidden(format!("only a project admin sets project {project}'s elevation policy")));
        }
        let text = serde_json::to_string(policy).map_err(|e| Error::BadRequest(e.to_string()))?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            owner_of(c, actor.scope(), project)?;
            let old = policy_of(c, project)?;
            // A group named anew as approvers is one the project already gives a role, or one the
            // admin naming it is in (D11's rule for giving a group a role): never another tenant's,
            // whose members would then see and decide this project's elevations.
            for g in policy.approvers.iter().filter_map(|a| a.strip_prefix("group:")).filter(|g| !old.approvers.iter().any(|x| x.strip_prefix("group:") == Some(*g))) {
                if crate::groups::load(c, g)?.is_none() {
                    return Err(Error::BadRequest(format!("no group {g}")));
                }
                let has_role = c.query_row("SELECT 1 FROM group_roles WHERE project_id = ? AND group_id = ?", [project, g], |r| r.get::<_, i64>(0)).optional()?.is_some();
                if !has_role {
                    crate::groups::may_assign(c, actor, g).map_err(|_| Error::Forbidden(format!("group {g} has no role on this project, and you aren't in it: only a group the project already gives a role, or one you're in, approves its elevations")))?;
                }
            }
            c.execute("UPDATE projects SET elevation = ? WHERE id = ?", params![text, project])?;
            record(c, now, "elevation.policy", project, actor, None, json!({ "old": old, "new": policy }))?;
            Ok::<_, Error>(())
        })?;
        self.run_events();
        Ok(policy.clone())
    }
}

fn policy_of(c: &code_sql::Conn<'_>, project: &str) -> Result<ElevationPolicy> {
    let stored: Option<Option<String>> = c.query_row("SELECT elevation FROM projects WHERE id = ?", [project], |r| r.get(0)).optional()?;
    Ok(stored.flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}
