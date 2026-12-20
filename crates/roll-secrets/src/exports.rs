//! Shared values across projects (docs/secrets.md, "Sharing across projects"): a project's admin
//! exports an environment's folder to another project, whose admin then imports it like one of
//! its own (`Import::project`). Both sides consent, both are audited, and removing the export cuts
//! every import of it off at once (it's checked on every read).
//!
//! What crosses is stored values only: plain values and managed credentials. A shared value with
//! a reference, or a live or dynamic link, would resolve against the other project's
//! environments and resources, so it doesn't show through.

use crate::access::{Action, Caller, Scope};
use crate::{Error, Result, Secrets, audit, envs, names};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS exports (
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    to_project TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    PRIMARY KEY (env_id, path, to_project)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS exports_to ON exports (to_project);
";

/// The most projects one folder is shared with.
const EXPORTS_MAX: usize = 50;

/// A folder shared with another project.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Export {
    /// The project it's shared with.
    pub project: String,
    #[serde(default, skip_deserializing)]
    pub created_at: i64,
    #[serde(default, skip_deserializing)]
    pub created_by: String,
}

/// What counts for nothing on a read, computed before its transaction: exports whose maker may no
/// longer manage what they share (`Secrets::dead_exports`: `(env_id, path, to_project)`), and a
/// protected folder's imports whose maker may no longer decide them (`Secrets::dead`:
/// `(env_id, path)`).
/// Exports whose lasting approval ended (`crate::lasting::lapsed`) are among the dead. What a read
/// crosses that's lasting access (a share, an import into an environment that asks) is noted as
/// used through `uses` (`crate::lasting::Uses`).
#[derive(Default)]
pub(crate) struct Dead {
    pub exports: std::collections::HashSet<(String, String, String)>,
    pub imports: std::collections::HashSet<(String, String)>,
    pub uses: Option<std::sync::Arc<crate::lasting::Uses>>,
}

impl Dead {
    /// Registration `id` of `project` read `env_id` ([`crate::lasting::Uses::note`]).
    pub(crate) fn used(&self, registration: &str, id: &str, env_id: &str, project: &str) {
        if let Some(u) = &self.uses {
            u.note(registration, id, env_id, project);
        }
    }
}

/// Whether `from_env_id`'s `path` is shared with `to_project` (inside a read or a write), and its
/// maker still may (`dead`).
pub(crate) fn exported(c: &Conn<'_>, from_env_id: &str, path: &str, to_project: &str, dead: &Dead) -> Result<bool> {
    if dead.exports.contains(&(from_env_id.to_string(), path.to_string(), to_project.to_string())) {
        return Ok(false);
    }
    Ok(c.query_row("SELECT 1 FROM exports WHERE env_id = ? AND path = ? AND to_project = ?", [from_env_id, path, to_project], |r| r.get::<_, i64>(0)).optional()?.is_some())
}

impl Secrets {
    /// The folders other projects share with `project`, ready to import (`Import`s).
    pub fn shared_with(&self, project: &str, caller: &Caller) -> Result<Vec<crate::Import>> {
        caller.need(Action::Read, &Scope::whole(project))?;
        self.project(project)?;
        let dead = self.dead_exports("x.to_project = ?", project)?;
        let rows: Vec<(String, crate::Import)> = self.db.read(|c| {
            c.query(
                "SELECT x.env_id, e.project_id, e.slug, x.path FROM exports x JOIN environments e ON e.id = x.env_id AND e.forgotten_at IS NULL WHERE x.to_project = ? ORDER BY e.project_id, e.slug, x.path",
                [project],
                |r| Ok((r.get(0)?, crate::Import { project: Some(r.get(1)?), environment: r.get(2)?, path: r.get(3)? })),
            )
        })?;
        Ok(rows.into_iter().filter(|(env, i)| !dead.exports.contains(&(env.clone(), i.path.clone(), project.to_string()))).map(|(_, i)| i).collect())
    }

    /// The projects `slug`'s `path` is shared with.
    pub fn exports(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<Vec<Export>> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path))?;
        self.project(project)?;
        self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            Ok(c.query("SELECT to_project, created_at, created_by FROM exports WHERE env_id = ? AND path = ? ORDER BY created_at", [&env.id, &path], |r| {
                Ok(Export { project: r.get(0)?, created_at: r.get(1)?, created_by: r.get(2)? })
            })?)
        })
    }

    /// Replace the projects `slug`'s `path` is shared with (an admin's: it hands the folder's
    /// values to every reader of those projects' importing folders). Sharing it with a project it
    /// isn't shared with yet decides who reads it, so it's a standing admin's (D16: an elevation
    /// does the work, never decides for others), and the export is theirs (`created_by`: the
    /// person, or the token that made it; re-checked on every read on its person's standing role:
    /// `Secrets::dead_exports`). A protected folder, or one
    /// under a folder policy, is shared only from that admin's own signed-in session
    /// ([`Secrets::decides_for_others`]), as its imports are set. Unsharing is any admin's: a token
    /// ends a share at once in an incident. Exports that stay are left as they were.
    pub fn set_exports(&self, project: &str, slug: &str, path: &str, list: Vec<Export>, caller: &Caller) -> Result<Vec<Export>> {
        let path = names::path(path)?;
        let at = Scope::at(project, slug, &path);
        caller.need(Action::Admin, &at)?;
        if list.len() > EXPORTS_MAX {
            return Err(Error::BadRequest(format!("a folder is shared with at most {EXPORTS_MAX} projects")));
        }
        let mut to: Vec<String> = list.into_iter().map(|e| e.project).collect();
        to.sort();
        to.dedup();
        self.project(project)?;
        // Protected, or under a folder policy: checked again in the write, so one set meanwhile counts.
        let guarded = |c: &Conn<'_>, env: &envs::EnvRow| -> Result<bool> { Ok(env.protected || !crate::folder_policy::covering(c, &env.id, &[path.as_str()])?.is_empty()) };
        let (was_guarded, had) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            Ok::<_, Error>((guarded(c, &env)?, shared(c, &env.id, &path)?))
        })?;
        // Decided before anything is told of the projects named.
        let adds = to.iter().any(|p| !had.contains(p));
        let by = if adds {
            let what = format!("sharing {slug}:{path} with other projects (every reader of their importing folders reads it)");
            // Lasting access where approved reveals are asked: an approval for exactly the
            // projects it adds.
            let added: Vec<&str> = to.iter().filter(|p| !had.contains(*p)).map(String::as_str).collect();
            let l = crate::reveal_requests::Lasting::new("export", path.clone(), slug, [path.clone()], None, added.join(", "));
            let lasted = caller.need_lasting(&at, &what, l)?;
            if was_guarded {
                self.decides_for_others(caller, &at, &format!("/dashboard/projects/{project}/secrets?env={slug}"), &what)?;
            } else if !self.standing_allows(caller, Action::Admin, &at)? {
                return Err(Error::Forbidden(format!("{what} takes an admin's own role here: a time-boxed elevation does the work, never decides for others")));
            }
            // A person's token's ends with the token (`did`), an admin's session's is their person's.
            Some((caller.did().to_string(), lasted))
        } else {
            None
        };
        for p in &to {
            if p == project {
                return Err(Error::BadRequest("a folder is shared with other projects (its own environments import it directly)".into()));
            }
            // A project the caller can't see is as missing as one that doesn't exist.
            if !caller.grants.sees(p) {
                return Err(Error::BadRequest(format!("no project {p}")));
            }
            self.workspace.get(roll_workspace::Scope::All, p).map_err(|_| Error::BadRequest(format!("no project {p}")))?;
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let have = shared(c, &env.id, &path)?;
            for p in have.iter().filter(|p| !to.contains(*p)) {
                c.execute("DELETE FROM exports WHERE env_id = ? AND path = ? AND to_project = ?", [&env.id, &path, p])?;
                crate::lasting::forget(c, "export", &crate::lasting::export_id(p, &path), Some(&env.id))?;
            }
            let added: Vec<&String> = to.iter().filter(|p| !have.contains(*p)).collect();
            if !added.is_empty() {
                let Some((by, lasted)) = &by else { return Err(Error::Conflict("conflict", format!("{slug}:{path} was shared meanwhile: try again"))) };
                if !was_guarded && guarded(c, &env)? {
                    return Err(Error::Conflict("conflict", format!("{slug}:{path} was protected meanwhile: sharing it is a standing admin's, from their session")));
                }
                for p in added {
                    c.execute("INSERT INTO exports (env_id, path, to_project, created_at, created_by) VALUES (?, ?, ?, ?, ?)", params![env.id, path, p, now, by])?;
                    lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "export", &crate::lasting::export_id(p, &path), Some(&env.id))?;
                }
            }
            let summary = if to.is_empty() { "shared with no project".to_string() } else { format!("shared with {}", to.join(", ")) };
            audit::record(c, self.keys()?, project, caller, "exports.set", Some(slug), Some(&path), &[], &summary, now)?;
            Ok(c.query("SELECT to_project, created_at, created_by FROM exports WHERE env_id = ? AND path = ? ORDER BY created_at", [&env.id, &path], |r| {
                Ok(Export { project: r.get(0)?, created_at: r.get(1)?, created_by: r.get(2)? })
            })?)
        })
    }
}

/// The projects `env_id`'s `path` is shared with now.
fn shared(c: &Conn<'_>, env_id: &str, path: &str) -> Result<Vec<String>> {
    Ok(c.query("SELECT to_project FROM exports WHERE env_id = ? AND path = ?", [env_id, path], |r| r.get(0))?)
}
