//! Org admins stop their org's tokens (docs/permissions.md, "Org admins"), after Entra's
//! administrative units (an admin role scoped to part of a tenant) and Agent ID's sponsors, who
//! disable but don't re-enable.
//!
//! An org's owners and admins list, suspend and revoke the grants whose every rule names only the
//! org or its projects (`roll_auth::roles::confined_within`, the reading roll secrets' cut-off and
//! a removal's revocations use). A grant reaching anything else is not there for them (404).
//! Making, widening and resuming stay with its owner or a roll admin: an admin who can stop but
//! not grant can't raise anyone's reach. Who runs which org, and which projects are in it, are the
//! workspace's, read on every request (`Workspace::org_admin_reach`), never cached: losing the role
//! ends it at once.

use crate::store::Grant;
use crate::{Access, Error, Result};

/// An org admin's stop, set on the answer for its audit row: the org it was done as, and who.
#[derive(Clone)]
pub(crate) struct OrgStop {
    pub org: String,
    pub by: String,
}

/// Whether `g` stays inside `reach` (an org and its projects): every rule, temporary ones too,
/// names only what's in it, and nothing else asks. A decoy or a workload login never does: a decoy
/// would give itself away, and a login is its identity's to end.
pub(crate) fn inside(g: &Grant, reach: &[String]) -> bool {
    let rules = roll_auth::scope::Scope(g.rules.0.iter().chain(g.temporary.iter().map(|t| &t.rule)).cloned().collect());
    !g.decoy && g.kind != "workload" && !rules.0.is_empty() && roll_auth::roles::confined_within(&rules, g.ask_otherwise, |p| reach.iter().any(|r| r == p))
}

impl Access {
    fn workspace_or_none(&self) -> Option<std::sync::Arc<roll_workspace::Workspace>> {
        self.workspace.get().cloned()
    }

    /// The org `org` names and what's in it, when `user` runs it (an owner or admin) now; `None`
    /// (the operator): any org. 404 otherwise, as the workspace answers someone outside an org.
    pub(crate) async fn org_reach(self: &std::sync::Arc<Self>, user: Option<String>, org: &str) -> Result<(String, Vec<String>)> {
        let no_org = || Error::NotFound(format!("no org {org}"));
        let Some(ws) = self.workspace_or_none() else { return Err(no_org()) };
        let r = org.to_string();
        let found = tokio::task::spawn_blocking(move || ws.org_admin_reach(user.as_deref(), &r)).await.map_err(|e| Error::Internal(e.to_string()))?;
        found.map_err(|e| Error::Internal(format!("reading orgs: {e}")))?.ok_or_else(no_org)
    }

    /// The org `user` may stop `g` as (one they own or admin that `g` stays inside), read now.
    pub(crate) async fn stops_as(self: &std::sync::Arc<Self>, user: &str, g: &Grant) -> Result<Option<String>> {
        let Some(ws) = self.workspace_or_none() else { return Ok(None) };
        let u = user.to_string();
        let orgs = tokio::task::spawn_blocking(move || ws.org_admin_reaches(&u)).await.map_err(|e| Error::Internal(e.to_string()))?;
        let orgs = orgs.map_err(|e| Error::Internal(format!("reading orgs: {e}")))?;
        Ok(orgs.into_iter().find(|(_, reach)| inside(g, reach)).map(|(org, _)| org))
    }
}
