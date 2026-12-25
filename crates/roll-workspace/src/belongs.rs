//! What a project's answer says of each card's resource beyond where the card lies: where it's at
//! home, and whether another project shows it too (docs/workspace.md, "Where a card's resource
//! belongs"). Nothing decides by it.
//!
//! A caller is told of another project only when they see it. What one they don't see has is said
//! the same way as nothing at all: the field is left out, never `false`, so nobody finds out from
//! their own canvas what a stranger's has.

use crate::{Actor, Kind, Project, Result, Workspace, members, orgs};
use roll_auth::scope::Action;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

/// Where a card's resource is at home, seen from the card's project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum At {
    Here,
    /// In another project the caller sees.
    Elsewhere,
    /// In none: only the operator is told, who sees every project.
    Nowhere,
}

/// What the caller may know of a card's resource. A field that's left out: there's nothing to
/// say, the caller may not know, or roll couldn't look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Belongs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<At>,
    /// Whether another project shows it too: `true` when the caller sees one that does, `false`
    /// only to the operator, who sees them all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
}

/// The homes and canvases of the resources asked about, by [`key`].
#[derive(Default)]
struct Places {
    homes: HashMap<String, String>,
    canvases: HashMap<String, HashSet<String>>,
    /// The projects the caller is in; `None`: the operator's scope, every one.
    reached: Option<HashSet<String>>,
}

fn key(kind: &str, r#ref: &str) -> String {
    format!("{kind}:{ref}")
}

/// How many projects one statement asks about (the operator's list is every project there is).
const AT_ONCE: usize = 500;

impl Workspace {
    /// What `actor` may know of each resource on `projects`' canvases, in their order: one read for
    /// all of them. One that fails leaves every field out (the canvas itself is never held up).
    pub fn belongs(&self, actor: &Actor, projects: &[Project]) -> Vec<Vec<Belongs>> {
        let places = match self.places(actor, projects) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "workspace: where the cards' resources belong can't be read; the answer doesn't say");
                return projects.iter().map(|p| vec![Belongs::default(); p.resources.len()]).collect();
            }
        };
        // Of every project named there, the ones the caller sees: they're in it, and the request's
        // grant reads it (a token may be for one project of theirs).
        let named: HashSet<&str> = places.homes.values().chain(places.canvases.values().flatten()).map(String::as_str).collect();
        let seen: HashSet<&str> = named.into_iter().filter(|id| places.reached.as_ref().is_none_or(|r| r.contains(*id)) && actor.allowed(id, Action::Read)).collect();
        projects
            .iter()
            .map(|p| {
                p.resources
                    .iter()
                    .map(|r| {
                        let key = key(r.kind.as_str(), &r.r#ref);
                        let home = match places.homes.get(&key) {
                            Some(h) if *h == p.id => Some(At::Here),
                            Some(h) if seen.contains(h.as_str()) => Some(At::Elsewhere),
                            // Not a service: roll apps keeps which project it's in itself, most have no home here.
                            None if actor.is_operator() && r.kind != Kind::Service && members::HOME_KINDS.contains(&r.kind) => Some(At::Nowhere),
                            _ => None,
                        };
                        let shown = places.canvases.get(&key).is_some_and(|on| on.iter().any(|id| *id != p.id && seen.contains(id.as_str())));
                        Belongs { home, shared: (shown || actor.is_operator()).then_some(shown) }
                    })
                    .collect()
            })
            .collect()
    }

    fn places(&self, actor: &Actor, projects: &[Project]) -> Result<Places> {
        self.db.read(|c| {
            let mut places = Places::default();
            for some in projects.chunks(AT_ONCE) {
                let ids: Vec<String> = some.iter().map(|p| p.id.clone()).collect();
                let marks = (1..=ids.len()).map(|n| format!("?{n}")).collect::<Vec<_>>().join(", ");
                let on = format!("(kind, ref) IN (SELECT kind, ref FROM resources WHERE project_id IN ({marks}))");
                let rows: Vec<(i64, String, String, String)> = c.query(
                    &format!("SELECT 1, kind, ref, project_id FROM homes WHERE {on} UNION ALL SELECT 0, kind, ref, project_id FROM resources WHERE {on}"),
                    &ids,
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                for (home, kind, r#ref, project) in rows {
                    let key = key(&kind, &r#ref);
                    if home == 1 {
                        places.homes.insert(key, project);
                    } else {
                        places.canvases.entry(key).or_default().insert(project);
                    }
                }
            }
            if let Some(user) = &actor.user {
                let reached: Vec<String> = c.query(
                    &format!(
                        "SELECT project_id FROM members WHERE user_id = ?1 UNION \
                         SELECT gr.project_id FROM group_members gm JOIN group_roles gr ON gr.group_id = gm.group_id WHERE gm.user_id = ?1 UNION \
                         SELECT x.id FROM ({}) x",
                        orgs::PROJECT_ROLES
                    ),
                    [user.as_str()],
                    |r| r.get(0),
                )?;
                places.reached = Some(reached.into_iter().collect());
            }
            Ok(places)
        })
    }
}
