//! A bot's repository permissions (§4.1). Full access is an owner-level rule, so a tool call
//! on one repo doesn't have to enumerate every repo. Only a list or a checkout needs names.

use super::{BotCaller, BotRow, level, level_name};
use crate::model::RepoRow;
use crate::{Caller, Code, RepoPermission, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Grant {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub permission: RepoPermission,
}

impl Grant {
    fn json(&self) -> Value {
        json!({ "repo": self.name, "level": level_name(self.permission) })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Full(BTreeMap<String, RepoPermission>),
    Selected(Vec<Grant>),
}

impl Access {
    /// The owner's repos and, only for a personal bot, the orgs its person can work in.
    /// A role change or an org opting out takes effect on the next request.
    pub fn owners(
        code: &Code,
        owner: &str,
        person: Option<&Caller>,
    ) -> Result<BTreeMap<String, RepoPermission>> {
        let mut owners = BTreeMap::from([(owner.to_owned(), RepoPermission::Write)]);
        if let Some(c @ Caller::Owner { orgs, .. }) = person {
            for id in orgs.0.keys() {
                if let Some(p) = Code::repo_permission(c, id) {
                    owners.insert(id.clone(), p.min(RepoPermission::Write));
                }
            }
            for chunk in orgs.0.keys().collect::<Vec<_>>().chunks(500) {
                let marks = vec!["?"; chunk.len()].join(",");
                let disabled: Vec<String> = code.db.sql().query(
                    &format!("SELECT owner_id FROM owner_bot_settings WHERE personal_bots = 0 AND owner_id IN ({marks})"),
                    chunk, |r| r.get(0),
                )?;
                for id in disabled {
                    owners.remove(&id);
                }
            }
        }
        Ok(owners)
    }

    /// Keep configured levels for the admin editing a selection, even if a role changed.
    pub fn selected(code: &Code, bot: &BotRow) -> Result<Self> {
        let rows = code.db.sql().query(
            "SELECT r.id, r.owner_id, o.name, r.name, a.level FROM bot_access a JOIN repos r ON r.id = a.repo_id \
             JOIN owners o ON o.id = r.owner_id WHERE a.bot_id = ? ORDER BY r.name, o.name",
            [bot.id.as_str()],
            |r| {
                let owner: String = r.get(1)?;
                let Some(permission) = level(&r.get::<_, String>(4)?) else { return Ok(None) };
                if !bot.personal() && owner != bot.owner_id {
                    return Ok(None);
                }
                Ok(Some(Grant { id: r.get(0)?, owner, name: format!("{}/{}", r.get::<_, String>(2)?, r.get::<_, String>(3)?), permission }))
            },
        )?;
        Ok(Self::Selected(rows.into_iter().flatten().collect()))
    }

    pub fn load(code: &Code, bot: &BotRow, person: Option<&Caller>) -> Result<Self> {
        let owners = Self::owners(code, &bot.owner_id, person)?;
        if bot.full_access {
            return Ok(Self::Full(owners));
        }
        let mut selected = Self::selected(code, bot)?;
        selected.limit(|owner| owners.get(owner).copied());
        Ok(selected)
    }

    fn permission(&self, owner: &str, repo: &str) -> Option<RepoPermission> {
        match self {
            Self::Full(owners) => owners.get(owner).copied(),
            Self::Selected(rows) => rows
                .iter()
                .find(|r| r.id == repo && r.owner == owner)
                .map(|r| r.permission),
        }
    }

    fn limit(&mut self, cap: impl Fn(&str) -> Option<RepoPermission>) {
        let apply = |p: &mut RepoPermission, max: Option<RepoPermission>| {
            let Some(max) = max else { return false };
            *p = (*p).min(max);
            true
        };
        match self {
            Self::Full(owners) => owners.retain(|id, p| apply(p, cap(id))),
            Self::Selected(rows) => rows.retain_mut(|r| apply(&mut r.permission, cap(&r.owner))),
        }
    }

    /// Only `owner`'s repos: a chat picks its checkout within its space (docs/code/bots.md §4.5).
    pub fn within(&mut self, owner: &str) {
        self.limit(|o| (o == owner).then_some(RepoPermission::Admin));
    }

    pub fn limit_to(&mut self, person: Option<&Caller>) {
        self.limit(|owner| person.and_then(|c| Code::repo_permission(c, owner)));
    }

    /// Pick one checkout without loading the complete list on each chat message.
    pub fn checkout(&self, code: &Code) -> Result<Option<RepoRow>> {
        let owners = match self {
            Self::Selected(rows) => {
                let best = rows.iter().min_by(|a, b| {
                    b.permission
                        .cmp(&a.permission)
                        .then_with(|| a.name.cmp(&b.name))
                });
                return Ok(best
                    .map(|r| code.db.repo_by_id(&r.id))
                    .transpose()?
                    .flatten());
            }
            Self::Full(owners) => owners,
        };
        for level in [RepoPermission::Write, RepoPermission::Read] {
            let ids: Vec<_> = owners
                .iter()
                .filter_map(|(id, p)| (*p == level).then_some(id))
                .collect();
            let mut candidates: Vec<(String, String)> = Vec::new();
            for chunk in ids.chunks(500) {
                let marks = vec!["?"; chunk.len()].join(",");
                candidates.extend(code.db.sql().query(
                    &format!("SELECT o.name || '/' || r.name AS full_name, r.id FROM repos r JOIN owners o ON o.id = r.owner_id WHERE r.owner_id IN ({marks}) ORDER BY full_name LIMIT 1"),
                    chunk, |r| Ok((r.get(0)?, r.get(1)?)),
                )?);
            }
            if let Some((_, id)) = candidates.into_iter().min() {
                return Ok(code.db.repo_by_id(&id)?);
            }
        }
        Ok(None)
    }

    pub fn repos(&self, code: &Code) -> Result<Vec<Grant>> {
        let owners = match self {
            Self::Selected(rows) => return Ok(rows.clone()),
            Self::Full(owners) => owners,
        };
        let mut rows = Vec::new();
        for chunk in owners.keys().collect::<Vec<_>>().chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            rows.extend(code.db.sql().query(
                &format!("SELECT r.id, r.owner_id, o.name, r.name FROM repos r JOIN owners o ON o.id = r.owner_id WHERE r.owner_id IN ({marks}) ORDER BY r.name, o.name"),
                chunk, |r| {
                    let owner: String = r.get(1)?;
                    Ok(Grant { id: r.get(0)?, permission: owners[&owner], owner, name: format!("{}/{}", r.get::<_, String>(2)?, r.get::<_, String>(3)?) })
                },
            )?);
        }
        Ok(rows)
    }

    /// A bot reading another bot's settings can only see what it could reach itself.
    pub fn json(&self, code: &Code, within: Option<&BotCaller>) -> Result<Vec<Value>> {
        let mut rows = self.repos(code)?;
        if let Some(me) = within {
            rows.retain_mut(|r| {
                let Some(cap) = me.access.permission(&r.owner, &r.id) else {
                    return false;
                };
                r.permission = r.permission.min(cap);
                true
            });
        }
        Ok(rows.iter().map(Grant::json).collect())
    }
}

impl BotCaller {
    pub(super) fn permission_on(&self, repo: &RepoRow) -> Option<RepoPermission> {
        self.access.permission(&repo.owner_id, &repo.id)
    }
}

/// Bots work without a grant (docs/code/bots.md §4.1): every bot nobody narrowed takes Full
/// access, with a row in its audit saying so. Narrowed is anything someone chose: a selected repo,
/// a `PUT …/access`, a selection at creation (`"mode":"selected"` in its `created` row, written
/// since Full access became the default) or being made by a narrowed bot. Only bots from before
/// that with an empty selection (a `created` row with no mode) count as never set.
pub(crate) fn full_by_default(c: &code_sql::Conn<'_>) -> code_sql::Result<()> {
    let bots: Vec<(String, String)> = c.query(
        "SELECT b.id, b.owner_id FROM bots b WHERE b.full_access = 0 AND NOT EXISTS (SELECT 1 FROM bot_access a WHERE a.bot_id = b.id) \
         AND NOT EXISTS (SELECT 1 FROM bot_audit u WHERE u.bot_id = b.id AND (u.action = 'access' OR (u.action = 'created' AND u.detail LIKE '%\"mode\":\"selected\"%'))) \
         AND NOT EXISTS (SELECT 1 FROM bots m WHERE m.id = b.created_by AND m.full_access = 0)",
        (),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    for (id, owner) in bots {
        c.execute("UPDATE bots SET full_access = 1 WHERE id = ?", [id.as_str()])?;
        super::audit(c, &owner, Some(&id), super::OPERATOR, "access", &json!({ "mode": "full", "why": "default" }))?;
    }
    Ok(())
}
