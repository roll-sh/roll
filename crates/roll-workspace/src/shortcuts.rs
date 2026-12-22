//! A person's shortcuts (docs/workspace.md, "Shortcuts"): an org they're in (all of it), or projects
//! and resources that live in one, kept in their own view. A shortcut is only where to look: it is read back only
//! while the person still reaches what it names (their roles now, every request), and says which
//! org it lives in. Leaving an org drops their shortcuts to it. Ownership, billing and permissions
//! stay the org's: nothing here is asked when someone acts on the thing itself.

use crate::{Error, Kind, Result, Workspace, groups};
use code_sql::{Conn, OptionalExtension, params};
use serde::Serialize;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS shortcuts (user_id TEXT NOT NULL, kind TEXT NOT NULL, ref TEXT NOT NULL, added_at INTEGER NOT NULL, PRIMARY KEY (user_id, kind, ref)) WITHOUT ROWID;
";

/// The most shortcuts a person keeps.
pub const SHORTCUTS_MAX: i64 = 100;

/// What a shortcut names: an org (`kind` `org`, `ref` its id: every project of it they reach, new
/// ones too), a project (`project`, its id) or a resource on one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Shortcut {
    pub kind: String,
    #[serde(rename = "ref")]
    pub r#ref: String,
    /// The project it is, or the one the resource is on; none for an org.
    pub project: Option<String>,
    /// Where it really lives, now.
    pub org: ShortcutOrg,
    pub added_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ShortcutOrg {
    pub id: String,
    pub name: String,
    pub display_name: String,
}

/// The kind as stored: `org`, `project`, or a resource kind's own name.
fn kind_of(kind: &str) -> Result<&'static str> {
    match kind {
        "org" => Ok("org"),
        "project" => Ok("project"),
        _ => Kind::parse(kind).map(Kind::as_str),
    }
}

fn org_row(r: &code_sql::Row<'_>) -> code_sql::Result<ShortcutOrg> {
    Ok(ShortcutOrg { id: r.get(0)?, name: r.get(1)?, display_name: r.get(2)? })
}

/// Where `kind`/`ref` lives for `user` now: the project and its org, when it's in an org's
/// namespace and they reach that project; an org itself, while they're in it.
fn locate(c: &Conn<'_>, user: &str, kind: &str, r#ref: &str) -> Result<Option<(Option<String>, ShortcutOrg)>> {
    if kind == "org" {
        let org = c.query_row("SELECT o.id, o.name, o.display_name FROM orgs o JOIN org_members m ON m.org_id = o.id WHERE o.id = ? AND m.user_id = ?", [r#ref, user], org_row).optional()?;
        return Ok(org.map(|o| (None, o)));
    }
    let projects: Vec<(String, String)> = if kind == "project" {
        c.query("SELECT id, owner FROM projects WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?)))?
    } else {
        c.query("SELECT r.project_id, p.owner FROM resources r JOIN projects p ON p.id = r.project_id WHERE r.kind = ? AND r.ref = ? ORDER BY r.project_id", [kind, r#ref], |r| Ok((r.get(0)?, r.get(1)?)))?
    };
    for (project, owner) in projects {
        if !owner.starts_with(roll_auth::roles::ORG_PREFIX) {
            continue;
        }
        let reaches = c.query_row(&format!("SELECT 1 WHERE {}", groups::REACHES), [project.as_str(), user], |r| r.get::<_, i64>(0)).optional()?.is_some();
        if !reaches {
            continue;
        }
        let org = c.query_row("SELECT id, name, display_name FROM orgs WHERE id = ?", [owner.as_str()], org_row).optional()?;
        if let Some(org) = org {
            return Ok(Some((Some(project), org)));
        }
    }
    Ok(None)
}

/// Drop `user`'s shortcuts to `org` and whatever lives in it now: they left it.
pub(crate) fn forget_org(c: &Conn<'_>, user: &str, org: &str) -> Result<()> {
    c.execute(
        "DELETE FROM shortcuts WHERE user_id = ?1 AND ((kind = 'org' AND ref = ?2) OR (kind = 'project' AND ref IN (SELECT id FROM projects WHERE owner = ?2)) OR (kind <> 'project' AND EXISTS (SELECT 1 FROM resources r WHERE r.owner = ?2 AND r.kind = shortcuts.kind AND r.ref = shortcuts.ref)))",
        params![user, org],
    )?;
    Ok(())
}

/// Drop `user`'s shortcuts to `project` and what's on it: it left the org they reached it through.
pub(crate) fn forget_project(c: &Conn<'_>, user: &str, project: &str) -> Result<()> {
    c.execute(
        "DELETE FROM shortcuts WHERE user_id = ?1 AND ((kind = 'project' AND ref = ?2) OR (kind <> 'project' AND EXISTS (SELECT 1 FROM resources r WHERE r.project_id = ?2 AND r.kind = shortcuts.kind AND r.ref = shortcuts.ref)))",
        params![user, project],
    )?;
    Ok(())
}

/// Drop everyone's shortcuts to `org` itself: it's deleted (empty, so nothing in it has any).
pub(crate) fn forget_deleted_org(c: &Conn<'_>, org: &str) -> Result<()> {
    c.execute("DELETE FROM shortcuts WHERE kind = 'org' AND ref = ?", [org])?;
    Ok(())
}

/// Drop every shortcut `user` has: their account is gone.
pub(crate) fn forget_user(c: &Conn<'_>, user: &str) -> Result<()> {
    c.execute("DELETE FROM shortcuts WHERE user_id = ?", [user])?;
    Ok(())
}

impl Workspace {
    /// `user`'s shortcuts they still reach, newest first, each with the org it lives in now.
    pub fn shortcuts(&self, user: &str) -> Result<Vec<Shortcut>> {
        self.db.read(|c| {
            let rows: Vec<(String, String, i64)> = c.query("SELECT kind, ref, added_at FROM shortcuts WHERE user_id = ? ORDER BY added_at DESC, kind, ref", [user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut out = Vec::new();
            for (kind, r#ref, added_at) in rows {
                if let Some((project, org)) = locate(c, user, &kind, &r#ref)? {
                    out.push(Shortcut { kind, r#ref, project, org, added_at });
                }
            }
            Ok(out)
        })
    }

    /// Keep a shortcut to `kind`/`ref` for `user`: something in an org they reach now.
    pub fn add_shortcut(&self, user: &str, kind: &str, r#ref: &str) -> Result<Shortcut> {
        let kind = kind_of(kind)?;
        if r#ref.is_empty() || r#ref.chars().count() > crate::REF_MAX {
            return Err(Error::BadRequest(format!("a ref is 1 to {} characters", crate::REF_MAX)));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let Some((project, org)) = locate(c, user, kind, r#ref)? else {
                return Err(Error::NotFound(format!("nothing you reach in an org is {kind} {ref}: a shortcut is to something in one of your orgs")));
            };
            let kept = c.query_row("SELECT added_at FROM shortcuts WHERE user_id = ? AND kind = ? AND ref = ?", [user, kind, r#ref], |r| r.get::<_, i64>(0)).optional()?;
            let added_at = match kept {
                Some(at) => at,
                None => {
                    let n: i64 = c.query_row("SELECT COUNT(*) FROM shortcuts WHERE user_id = ?", [user], |r| r.get(0))?;
                    if n >= SHORTCUTS_MAX {
                        return Err(Error::Limit(format!("a person keeps at most {SHORTCUTS_MAX} shortcuts: remove one first")));
                    }
                    c.execute("INSERT INTO shortcuts (user_id, kind, ref, added_at) VALUES (?, ?, ?, ?)", params![user, kind, r#ref, now])?;
                    now
                }
            };
            Ok(Shortcut { kind: kind.to_string(), r#ref: r#ref.to_string(), project, org, added_at })
        })
    }

    /// Drop `user`'s shortcut to `kind`/`ref`, if they have one.
    pub fn remove_shortcut(&self, user: &str, kind: &str, r#ref: &str) -> Result<()> {
        let kind = kind_of(kind)?;
        self.db.write(|c| {
            c.execute("DELETE FROM shortcuts WHERE user_id = ? AND kind = ? AND ref = ?", [user, kind, r#ref])?;
            Ok(())
        })
    }
}
