//! Names of orgs with nothing in them come free (docs/orgs.md, "Names"), so that nobody keeps one
//! by only taking it.
//!
//! Each org is looked at once a day. One that had nothing real in it for [`EMPTY_MS`] has its
//! owners told; if there's still nothing [`NOTICE_MS`] later, it's renamed to a name roll makes up
//! and stays as it is otherwise. What counts as real is the products' to say ([`OrgUse`]): code in a
//! repository, a resource in a project, a plan. Not knowing counts as in use, and an org found in
//! use starts over.

use crate::members::{Actor, random};
use crate::orgs::OrgChange;
use crate::{Error, Result, Workspace};
use code_sql::params;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS org_name_use (
    org_id TEXT PRIMARY KEY,
    looked_at INTEGER NOT NULL,
    used INTEGER NOT NULL DEFAULT 0,
    empty_since INTEGER,
    told_at INTEGER
) WITHOUT ROWID;
";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// How long an org has nothing in it before its owners are told.
pub const EMPTY_MS: i64 = 30 * DAY_MS;
/// How long after that its name comes free.
pub const NOTICE_MS: i64 = 14 * DAY_MS;
/// The most orgs one pass looks at.
const BATCH: i64 = 500;
/// A name roll makes up: `org-` and eight of these.
const MADE_UP: &str = "org-";

/// What's in an org outside the workspace, and where its owners hear of its name (rolld answers).
pub trait OrgUse: Send + Sync {
    /// Whether something real is in org `id` (its roll code owner is `code_owner`), or it's on a
    /// plan. A project's resources are the workspace's own to see.
    fn in_use(&self, id: &str, code_owner: Option<&str>) -> std::result::Result<bool, String>;
    /// What its owners hear now. Said again on every pass: only what's new reaches them.
    fn tell(&self, id: &str, name: &str, news: NameNews) -> std::result::Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameNews {
    /// Its name comes free then (Unix milliseconds), unless something is in it by that time.
    FreeAt(i64),
    /// Something is in it: it keeps its name.
    Kept,
    /// Its name is free, and it has another.
    Free,
}

struct Seen {
    id: String,
    name: String,
    code_owner: Option<String>,
    created_at: i64,
    used: bool,
    empty_since: Option<i64>,
    told_at: Option<i64>,
}

fn made_up(name: &str) -> bool {
    name.strip_prefix(MADE_UP).is_some_and(|r| r.len() == 8 && r.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7')))
}

impl Workspace {
    /// Who says what's in an org (set once, by rolld). Without it no name comes free.
    pub fn set_org_use(&self, u: std::sync::Arc<dyn OrgUse>) {
        let _ = self.org_use.set(u);
    }

    /// Look at the orgs that are due, tell the owners of those with nothing in them, and free the
    /// names whose time is up: how many it freed. One node runs it, now and then.
    pub fn sweep_unused_orgs(&self, now: i64) -> Result<usize> {
        let Some(u) = self.org_use.get() else { return Ok(0) };
        // One whose owners were told is looked at each hour: what they put in it counts soon.
        let due: Vec<Seen> = self.db.read(|c| {
            c.query(
                "SELECT o.id, o.name, o.code_owner, o.created_at, COALESCE(u.used, 0), u.empty_since, u.told_at FROM orgs o LEFT JOIN org_name_use u ON u.org_id = o.id \
                 WHERE COALESCE(u.looked_at, 0) <= CASE WHEN u.told_at IS NULL THEN ?1 ELSE ?2 END ORDER BY COALESCE(u.looked_at, 0), o.id LIMIT ?3",
                params![now - DAY_MS, now - HOUR_MS, BATCH],
                |r| {
                    Ok(Seen { id: r.get(0)?, name: r.get(1)?, code_owner: r.get(2)?, created_at: r.get(3)?, used: r.get::<_, i64>(4)? != 0, empty_since: r.get(5)?, told_at: r.get(6)? })
                },
            )
        })?;
        let mut freed = 0;
        for org in due {
            match self.look(u.as_ref(), now, &org) {
                Ok(f) => freed += usize::from(f),
                Err(e) => tracing::warn!(org = %org.id, error = %e, "workspace: looking at whether an org is used failed; tried again"),
            }
        }
        Ok(freed)
    }

    fn look(&self, u: &dyn OrgUse, now: i64, org: &Seen) -> Result<bool> {
        let tell = |news| u.tell(&org.id, &org.name, news).map_err(Error::Internal);
        // A name roll made up is nobody's to want.
        let used = made_up(&org.name) || self.holds_something(&org.id)? || u.in_use(&org.id, org.code_owner.as_deref()).map_err(Error::Internal)?;
        if used {
            if org.told_at.is_some() {
                tell(NameNews::Kept)?;
            }
            self.saw(&org.id, now, true, None, None)?;
            return Ok(false);
        }
        // Never used: from the day it was made.
        let since = org.empty_since.unwrap_or(if org.used { now } else { org.created_at });
        let told_at = org.told_at.or_else(|| (now - since >= EMPTY_MS).then_some(now));
        let Some(told) = told_at else {
            self.saw(&org.id, now, org.used, Some(since), None)?;
            return Ok(false);
        };
        if now < told + NOTICE_MS {
            tell(NameNews::FreeAt(told + NOTICE_MS))?;
            self.saw(&org.id, now, org.used, Some(since), told_at)?;
            return Ok(false);
        }
        let name = format!("{MADE_UP}{}", random(8));
        self.update_org(&Actor::operator(), &org.id, &OrgChange { name: Some(name.clone()), ..Default::default() })?;
        if !org.used {
            // No link ever led anywhere there: it isn't kept for anybody.
            self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM org_name_holds WHERE name = ? AND org_id = ?", [org.name.as_str(), org.id.as_str()])?))?;
        }
        self.saw(&org.id, now, org.used, None, None)?;
        tracing::info!(org = %org.id, name = %org.name, now = %name, "workspace: an unused org's name is free");
        tell(NameNews::Free)?;
        Ok(true)
    }

    fn saw(&self, org: &str, now: i64, used: bool, empty_since: Option<i64>, told_at: Option<i64>) -> Result<()> {
        self.db.write(|c| {
            Ok::<_, Error>(c.execute(
                "INSERT INTO org_name_use (org_id, looked_at, used, empty_since, told_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (org_id) DO UPDATE SET looked_at = excluded.looked_at, used = excluded.used, empty_since = excluded.empty_since, told_at = excluded.told_at",
                params![org, now, i64::from(used), empty_since, told_at],
            )?)
        })?;
        Ok(())
    }

    /// Whether a project of org `id`, or one shared with it, has a resource, or an org affiliated with
    /// it is in use (or wasn't looked at yet). Shared with an org of one person, a project is nobody
    /// else's to see: one would keep as many names as they like.
    fn holds_something(&self, id: &str) -> Result<bool> {
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT CASE WHEN EXISTS (SELECT 1 FROM projects p JOIN resources r ON r.project_id = p.id WHERE p.owner = ?1) \
                 OR (EXISTS (SELECT 1 FROM groups g JOIN group_roles gr ON gr.group_id = g.id JOIN resources r ON r.project_id = gr.project_id WHERE g.source = 'org:' || ?1) \
                     AND (SELECT COUNT(*) FROM org_members WHERE org_id = ?1) > 1) \
                 OR EXISTS (SELECT 1 FROM org_affiliations a LEFT JOIN org_name_use u ON u.org_id = a.child_id WHERE a.parent_id = ?1 AND u.empty_since IS NULL) THEN 1 ELSE 0 END",
                [id],
                |r| r.get::<_, i64>(0),
            )
        })? != 0)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_made_up_name_is_told_from_one_somebody_chose() {
        assert!(super::made_up(&format!("org-{}", crate::members::random(8))));
        assert!(!super::made_up("org-chart") && !super::made_up("org-planning1") && !super::made_up("acme"));
    }
}
