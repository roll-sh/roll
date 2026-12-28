//! What a request takes out of the projects it counts as being in (docs/permissions.md,
//! "Guardrails"): read for rolld's gate before the request runs ([`Workspace::leaving`]), and again
//! inside the write that does it ([`held`]).
//!
//! A thing is in its home; one with no home is in every project whose canvas it's on. A card of
//! something at home elsewhere only shows it, so taking that card away takes nothing out. Taking the
//! card off the home's own canvas counts as leaving though a guardrail goes by the home too
//! (`roll_auth::scope::Resource::home`): servers from before that went by the canvas alone. A service is in the project roll apps keeps it in and an MCP upstream only in
//! its home, whatever canvas shows them.

use crate::{Kind, Refusal, Result, Workspace};
use code_sql::{Conn, OptionalExtension};
use roll_auth::Fixed;

/// A way out of a project.
#[derive(Clone, Copy, Debug)]
pub enum Way<'a> {
    /// Its card comes off `project`'s canvas.
    Off { project: &'a str, kind: Kind, r#ref: &'a str },
    /// It's put on `project`'s canvas, off another of the same owner's.
    Onto { project: &'a str, kind: Kind, r#ref: &'a str },
    /// `project` becomes its home.
    Home { project: &'a str, kind: Kind, r#ref: &'a str },
    /// The project itself goes.
    Gone(&'a str),
}

/// One thing that leaves: the projects it's in, and those it would be in after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leaving {
    pub kind: Kind,
    pub r#ref: String,
    pub was: Vec<String>,
    pub is: Vec<String>,
}

impl Kind {
    /// The product it's a resource of, as rules name it.
    pub fn product(self) -> &'static str {
        match self {
            Kind::Stream => "streams",
            Kind::Bucket => "storage",
            Kind::Queue => "queues",
            Kind::Repo | Kind::Ci => "code",
            Kind::Service => "apps",
            Kind::McpUpstream => "mcp",
            k => k.as_str(),
        }
    }
}

impl Workspace {
    /// What `way` takes out of a project, as things are now.
    pub fn leaving(&self, way: Way<'_>) -> Result<Vec<Leaving>> {
        let id = |kind: Kind, r: &str| self.canonical(kind, r).unwrap_or_else(|_| r.to_string());
        // Before the read: a search cluster's asks search, and the read holds a connection.
        let own;
        let way = match way {
            Way::Off { project, kind, r#ref } => {
                own = id(kind, r#ref);
                Way::Off { project, kind, r#ref: &own }
            }
            Way::Onto { project, kind, r#ref } => {
                own = id(kind, r#ref);
                Way::Onto { project, kind, r#ref: &own }
            }
            Way::Home { project, kind, r#ref } => {
                own = id(kind, r#ref);
                Way::Home { project, kind, r#ref: &own }
            }
            Way::Gone(_) => way,
        };
        self.db.read(|c| leaving(c, way))
    }

    /// The repos of `owner` that are on some canvas.
    pub fn repos_shown_of(&self, owner: &str) -> Result<Vec<String>> {
        let prefix = format!("{}/", owner.to_ascii_lowercase());
        self.db.read(|c| {
            let sql = "SELECT DISTINCT ref FROM resources WHERE kind = 'repo' AND substr(lower(ref), 1, ?) = ? ORDER BY ref";
            Ok(c.query(sql, code_sql::params![prefix.len() as i64, prefix], |r| r.get(0))?)
        })
    }
}

/// Refuse `way` when it takes something out of what one of `fixed` names, inside its own write.
pub(crate) fn held(c: &Conn<'_>, fixed: &Fixed, way: Way<'_>) -> Result<()> {
    if fixed.is_empty() {
        return Ok(());
    }
    for l in leaving(c, way)? {
        if let Some(s) = fixed.out_of(l.kind.product(), &l.r#ref, &l.was, &l.is) {
            return Err(crate::Error::Refused(Refusal { status: 403, code: "policy_never".into(), message: s.refusal(&format!("{} {}", l.kind.product(), l.r#ref)) }));
        }
    }
    Ok(())
}

/// Its cards: whose canvas, the project, and the ref as it was placed. A repo's in any spelling, as
/// [`Workspace::projects_of_repo`] finds them.
fn cards(c: &Conn<'_>, kind: Kind, r#ref: &str) -> Result<Vec<(String, String, String)>> {
    let (same, names) = if kind == Kind::Repo {
        let name = roll_auth::scope::bare_repo(r#ref).to_ascii_lowercase();
        ("lower(ref)", [format!("{name}.git"), name])
    } else {
        ("ref", [r#ref.to_string(), r#ref.to_string()])
    };
    let sql = format!("SELECT owner, project_id, ref FROM resources WHERE kind = ? AND {same} IN (?, ?) ORDER BY project_id, ref");
    Ok(c.query(&sql, [kind.as_str(), names[0].as_str(), names[1].as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
}

fn home(c: &Conn<'_>, kind: Kind, r#ref: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT project_id FROM homes WHERE kind = ? AND ref = ?", [kind.as_str(), r#ref], |r| r.get(0)).optional()?)
}

fn leaving(c: &Conn<'_>, way: Way<'_>) -> Result<Vec<Leaving>> {
    let one = match way {
        // A service is in the project roll apps keeps it in; an upstream only in its home.
        Way::Off { kind: Kind::Service | Kind::McpUpstream, .. } | Way::Onto { kind: Kind::Service | Kind::McpUpstream, .. } | Way::Home { kind: Kind::Service, .. } => None,
        Way::Off { project, kind, r#ref } => left(c, kind, r#ref, |_, p, r| p == project && r == r#ref, None, None)?,
        Way::Onto { project, kind, r#ref } => {
            let owner: Option<String> = c.query_row("SELECT owner FROM projects WHERE id = ?", [project], |r| r.get(0)).optional()?;
            left(c, kind, r#ref, |o, p, r| p != project && r == r#ref && Some(o) == owner.as_deref(), None, Some(project))?
        }
        Way::Home { project, kind, r#ref } => {
            // With no home yet, its canvases are where it is.
            let was = match home(c, kind, r#ref)? {
                Some(h) => vec![h],
                None if kind == Kind::McpUpstream => Vec::new(),
                None => cards(c, kind, r#ref)?.into_iter().map(|(_, p, _)| p).collect(),
            };
            Some(Leaving { kind, r#ref: r#ref.to_string(), was, is: vec![project.to_string()] })
        }
        Way::Gone(project) => {
            let sql = "SELECT kind, ref FROM resources WHERE project_id = ?1 UNION SELECT kind, ref FROM homes WHERE project_id = ?1 ORDER BY 1, 2";
            let here: Vec<(String, String)> = c.query(sql, [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for (kind, r#ref) in here {
                let kind = Kind::parse(&kind)?;
                if kind != Kind::Service {
                    out.extend(left(c, kind, &r#ref, |_, p, _| p == project, Some(project), None)?);
                }
            }
            return Ok(out);
        }
    };
    Ok(one.into_iter().collect())
}

/// `kind ref` as it leaves the canvases whose card `goes` (owner, project, ref), and its home when
/// that's `gone`; its card on `to` after. `None`: nothing goes, or it's at home somewhere it isn't
/// leaving.
fn left(c: &Conn<'_>, kind: Kind, r#ref: &str, goes: impl Fn(&str, &str, &str) -> bool, gone: Option<&str>, to: Option<&str>) -> Result<Option<Leaving>> {
    let home = home(c, kind, r#ref)?;
    let cards = if kind == Kind::McpUpstream { Vec::new() } else { cards(c, kind, r#ref)? };
    let (off, stay): (Vec<_>, Vec<_>) = cards.into_iter().partition(|(o, p, r)| goes(o, p, r));
    let leaves = match &home {
        Some(h) => gone == Some(h.as_str()) || off.iter().any(|(_, p, _)| p == h),
        None => !off.is_empty(),
    };
    if !leaves {
        return Ok(None);
    }
    let is = stay.iter().map(|(_, p, _)| p.clone()).chain(to.map(str::to_string)).collect();
    let was = home.map_or_else(|| off.into_iter().chain(stay).map(|(_, p, _)| p).collect(), |h| vec![h]);
    Ok(Some(Leaving { kind, r#ref: r#ref.to_string(), was, is }))
}
