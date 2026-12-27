//! Whether someone still stands as they did, looked up now (never cached): what a person made
//! (`Secrets::maker_reaches`, `maker_stands`) and an approval a person decided for another
//! ([`Stand::approver_stands`]). Its parts are cloned out of [`crate::Secrets`] (the database,
//! roll-access, the people directory and the workspace), so a person's reveal gate
//! (`reveal_requests::RevealGate`) asks it at each use of an approval, as `Secrets` does.

use crate::access::{Action, GrantGrants, Scope};
use crate::caller::Origin;
use crate::folder_policy::Standing;
use crate::{Error, Result, envs};
use code_sql::{Db, OptionalExtension};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct Stand {
    pub(crate) db: Db,
    pub(crate) grants: Option<Arc<dyn roll_auth::Grants>>,
    pub(crate) people: Option<Arc<dyn crate::access::People>>,
    pub(crate) workspace: Arc<roll_workspace::Workspace>,
}

impl Stand {
    /// Which environments are protected (a protection policy) and which are previews', for rules.
    pub(crate) fn protected(&self) -> crate::access::Protected {
        let db = self.db.clone();
        crate::access::Protected::of(move |project| {
            let envs = db.query("SELECT slug, protected, kind FROM environments WHERE project_id = ?", [project], |r| {
                Ok((r.get(0)?, Some(crate::access::Mark { protected: r.get::<_, i64>(1)? != 0, preview: r.get::<_, String>(2)? == "ephemeral" })))
            });
            let envs = envs.ok()?;
            Some(envs.into_iter().collect())
        })
    }

    /// The session grant of someone who reaches nothing.
    pub(crate) fn no_session(&self, user: &str) -> GrantGrants {
        let g = roll_auth::Grant { id: format!("session:{user}").into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(roll_auth::scope::Scope(vec![])), user: Some(user.into()), ask_otherwise: false, consented: false };
        GrantGrants(g, self.protected())
    }

    /// roll-access's grant `id` as it is now (`Secrets::grant_now`).
    pub(crate) fn grant_now(&self, id: &str) -> Result<Option<roll_auth::Grant>> {
        match &self.grants {
            Some(g) => g.try_grant(id).map_err(|e| Error::Internal(format!("looking up a token: {e}"))),
            None => Ok(None),
        }
    }

    /// A person's account (`Secrets::person`).
    pub(crate) fn person(&self, user: &str) -> Result<Option<crate::access::Person>> {
        match &self.people {
            Some(p) => p.person(user).map_err(|e| Error::Internal(format!("looking up a person's account: {e}"))),
            None => Ok(None),
        }
    }

    /// `user`'s session grant now (`Secrets::session_grants_now`).
    pub(crate) fn session_grants_now(&self, user: &str) -> Result<GrantGrants> {
        let found = match &self.grants {
            Some(g) => g.try_session(user).map_err(|e| Error::Internal(format!("looking up a person's session grant: {e}")))?,
            None => None,
        };
        Ok(found.map_or_else(|| self.no_session(user), |g| GrantGrants(g, self.protected())))
    }

    /// `user`'s standing rules now (`Secrets::standing_grants_now`).
    pub(crate) fn standing_grants_now(&self, user: &str) -> Result<GrantGrants> {
        let found = match &self.grants {
            Some(g) => g.try_standing(user).map_err(|e| Error::Internal(format!("looking up a person's session grant: {e}")))?,
            None => None,
        };
        Ok(found.map_or_else(|| self.no_session(user), |g| GrantGrants(g, self.protected())))
    }

    /// Who made `by` in the end (`Secrets::maker`).
    pub(crate) fn maker(&self, by: &str) -> Result<Origin> {
        let mut by = by.to_string();
        for _ in 0..16 {
            if crate::access::is_person(&by) {
                return Ok(Origin::Person(by));
            }
            let parent: Option<String> = if let Some(id) = by.strip_prefix("token:") {
                match &self.grants {
                    // roll-access as it answers now: a person's token continues with them.
                    Some(_) => match self.grant_now(id)? {
                        None => return Ok(Origin::Gone),
                        Some(g) => match &g.user {
                            Some(user) => Some(user.to_string()),
                            None => return Ok(Origin::Operator),
                        },
                    },
                    None => return Ok(Origin::Operator),
                }
            } else if let Some(i) = by.strip_prefix("identity:") {
                self.db.read(|c| c.query_row("SELECT created_by FROM identities WHERE id = ?", [i], |r| r.get::<_, String>(0)).optional())?
            } else {
                return Ok(Origin::Operator);
            };
            let Some(parent) = parent else { return Ok(Origin::Gone) };
            by = parent;
        }
        Ok(Origin::Gone)
    }

    /// `Secrets::maker_reaches` (`standing`: `maker_stands`).
    pub(crate) fn maker_reaches_as(&self, by: &str, needs: &[(Action, Scope<'_>)], standing: bool) -> Result<bool> {
        match self.maker(by)? {
            Origin::Gone => Ok(false),
            Origin::Operator => Ok(true),
            Origin::Person(user) => {
                let Some(p) = self.person(&user)? else { return Ok(false) };
                if p.admin {
                    return Ok(true);
                }
                let session = if standing { self.standing_grants_now(&user)? } else { self.session_grants_now(&user)? };
                Ok(!needs.is_empty() && needs.iter().all(|(a, at)| crate::access::Grants::allows(&session, *a, at)))
            }
        }
    }

    /// Group `g`'s members now (a `group:` approver), at most 5,000; none when it's gone.
    pub(crate) fn group_members_now(&self, g: &str) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let mut after = String::new();
        for _ in 0..10 {
            let Ok(page) = self.workspace.group_members(None, g, &after, roll_workspace::groups::MEMBERS_PAGE_MAX) else { break };
            let Some(last) = page.last().map(|m| m.user.clone()) else { break };
            let full = page.len() as i64 == roll_workspace::groups::MEMBERS_PAGE_MAX;
            out.extend(page.into_iter().map(|m| m.user));
            if !full {
                break;
            }
            after = last;
        }
        out
    }

    /// The project's members' roles now, and the members now of each group `slug`'s approvers or
    /// its folders' name (`Secrets::standing`, with no request being applied).
    pub(crate) fn standing(&self, project: &str, slug: &str) -> Standing {
        // Their own role or a group's, the highest (a group admin is a `role:admin` approver).
        let roles = self.workspace.roles_in(project).map(|rs| rs.into_iter().collect()).unwrap_or_default();
        let named: std::collections::BTreeSet<String> = self
            .db
            .read(|c| {
                let env = envs::by_slug(c, project, slug)?;
                let mut named: std::collections::BTreeSet<String> = crate::folder_policy::groups_named(&env.approvers).map(String::from).collect();
                for p in crate::folder_policy::all(c, &env.id)? {
                    named.extend(crate::folder_policy::groups_named(&p.approvers).map(String::from));
                }
                Ok::<_, Error>(named)
            })
            .unwrap_or_default();
        let groups = named.into_iter().map(|g| (g.clone(), self.group_members_now(&g))).collect();
        Standing { roles, counts: None, people: Default::default(), now: self.db.now_ms().unwrap_or(0), groups, viewer: None }
    }

    /// Whether `by`, who approved a reveal request for folder `path` of `slug`, could still decide
    /// it, as `Secrets::decide_reveal_request` asks: an admin of the folder on their standing role
    /// (an elevation never decides for others) and an approver of the environment's changes there.
    /// An approval counts as its approver is now, at each use, as a change request's approvals do.
    pub(crate) fn approver_stands(&self, project: &str, slug: &str, path: &str, by: &str) -> Result<bool> {
        if !self.maker_reaches_as(by, &[(Action::Admin, Scope::at(project, slug, path))], true)? {
            return Ok(false);
        }
        let st = self.standing(project, slug);
        Ok(self
            .db
            .read(|c| {
                let env = envs::by_slug(c, project, slug)?;
                crate::folder_policy::gates(c, &env, &[path])
            })
            .is_ok_and(|gates| crate::folder_policy::may_review(&gates, by, &st)))
    }
}
