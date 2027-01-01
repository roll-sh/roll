//! A project's events feed (docs/workspace.md, "Events"): who joined, left or changed role, which
//! groups hold a role, invites, the project itself, and what's on its canvas (placed, taken off, a
//! resource's provisioning flipping), in order after a cursor. roll MCP serves it as
//! `workspace.event`, the way roll secrets' feed is `secrets.event`.
//!
//! Each event later takes a place in one sequence across every project (`gseq`), given by the
//! sequencer after the commit ([`crate::feed`], `GET /v1/workspace/feed`, "The live feed").
//!
//! An event is written in the change's own write ([`emit`]), so its position is taken there: the
//! project's head row (`project_event_heads`) incremented under its row lock (on Postgres a second
//! writer waits for it, or loses a serializable race and runs again; on SQLite there's one writer).
//! Rows therefore commit in `seq` order, and a follower past 7 has already been able to see 6. Never
//! a Postgres sequence: those commit out of order, and a follower would skip one forever. `data`
//! holds ids, handles, group names, roles and reasons, and always `actor`: never a token, a code, or
//! an email (an invite's address is shown only to whoever sees the project's invites).

use crate::{Error, Result, Scope, Workspace, owner_of};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS project_event_heads (
    project_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS project_events (
    project_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    subject TEXT,
    data TEXT NOT NULL,
    PRIMARY KEY (project_id, seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS project_events_subject ON project_events (project_id, subject, seq);
";

/// A resource's provisioning while it isn't ready (docs/workspace.md, "Provisioning"): keyed by the
/// resource alone, whichever canvases it's on; `ready` deletes the row.
pub(crate) const PROVISIONING_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS provisioning (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    state TEXT NOT NULL,
    error TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY (kind, ref)
) WITHOUT ROWID;
";

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Someone became a member: the project's maker, or an invite accepted.
    MemberAdded,
    /// Someone left, was removed, or their account was deleted (`reason`: `removed`, `left`,
    /// `offboarded`).
    MemberRemoved,
    MemberRoleChanged,
    /// A member's account can't sign in any more (an admin or SCIM disabled it): they keep their
    /// membership, which counts for nothing until it's enabled again.
    MemberDeactivated,
    /// A group was given a role on the project, or its role changed.
    GroupRoleSet,
    /// A group's role was taken away, or the group was deleted.
    GroupRoleRemoved,
    InviteSent,
    InviteAccepted,
    /// An invite stopped working before it was used (`reason`).
    InviteRevoked,
    /// The project was made (`name`, `owner`).
    ProjectCreated,
    /// Its name, description or icon changed (`name`, `description`, `icon`: whether it changed).
    ProjectUpdated,
    /// It was deleted (kept to be restored a while).
    ProjectDeleted,
    /// It came back.
    ProjectRestored,
    /// A resource was put on its canvas, moved on it, or moved here from another project (`from`).
    ResourcePlaced,
    /// A resource was taken off (`reason`: `removed`, `moved` with `to`, or `deleted` by its product).
    ResourceRemoved,
    /// A resource's provisioning flipped (`state`: `creating`, `ready`, `failed` with `error`).
    ResourceState,
    /// Part of a resource changed state in its product (a search cluster's connector: `part`,
    /// `id`, `state`, `count`, `reason`): the product's own status is the truth, this says read it.
    ResourceChanged,
}

pub const KINDS: &[Kind] = &[
    Kind::MemberAdded,
    Kind::MemberRemoved,
    Kind::MemberRoleChanged,
    Kind::MemberDeactivated,
    Kind::GroupRoleSet,
    Kind::GroupRoleRemoved,
    Kind::InviteSent,
    Kind::InviteAccepted,
    Kind::InviteRevoked,
    Kind::ProjectCreated,
    Kind::ProjectUpdated,
    Kind::ProjectDeleted,
    Kind::ProjectRestored,
    Kind::ResourcePlaced,
    Kind::ResourceRemoved,
    Kind::ResourceState,
    Kind::ResourceChanged,
];

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::MemberAdded => "member.added",
            Kind::MemberRemoved => "member.removed",
            Kind::MemberRoleChanged => "member.role_changed",
            Kind::MemberDeactivated => "member.deactivated",
            Kind::GroupRoleSet => "group.role_set",
            Kind::GroupRoleRemoved => "group.role_removed",
            Kind::InviteSent => "invite.sent",
            Kind::InviteAccepted => "invite.accepted",
            Kind::InviteRevoked => "invite.revoked",
            Kind::ProjectCreated => "project.created",
            Kind::ProjectUpdated => "project.updated",
            Kind::ProjectDeleted => "project.deleted",
            Kind::ProjectRestored => "project.restored",
            Kind::ResourcePlaced => "resource.placed",
            Kind::ResourceRemoved => "resource.removed",
            Kind::ResourceState => "resource.state",
            Kind::ResourceChanged => "resource.changed",
        }
    }
}

/// The projects whose canvas `kind ref` (`?1`, `?2`) is on, those it's shared with too.
const CANVASES: &str = "SELECT project_id FROM resources WHERE kind = ?1 AND ref = ?2 UNION SELECT project_id FROM thing_shares WHERE kind = ?1 AND ref = ?2 ORDER BY project_id";

/// The head row `head` moved on by `n`, under its row lock: its new position.
pub(crate) fn take(c: &Conn<'_>, head: &str, n: i64) -> Result<i64> {
    let up = |c: &Conn<'_>| -> Result<Option<i64>> { Ok(c.query("UPDATE project_event_heads SET seq = seq + ? WHERE project_id = ? RETURNING seq", params![n, head], |r| r.get(0))?.pop()) };
    match up(c)? {
        Some(s) => Ok(s),
        None => {
            c.execute("INSERT INTO project_event_heads (project_id, seq) VALUES (?, 0) ON CONFLICT (project_id) DO NOTHING", [head])?;
            up(c)?.ok_or_else(|| Error::Internal("the events head vanished".into()))
        }
    }
}

/// Record `kind` in `project`'s feed, in the caller's write: the next `seq`, taken from the
/// project's head under its row lock. Its place in the live feed (`gseq`) is the sequencer's to
/// give, after the commit (`feed::Workspace::sequence`): no write holds anything across projects.
/// `subject` is the person, group, invite or resource (`kind:ref`) it's about.
pub(crate) fn emit(c: &Conn<'_>, project: &str, at: i64, kind: Kind, subject: &str, actor: &str, data: Value) -> Result<i64> {
    let Value::Object(mut data) = data else { return Err(Error::Internal("an event's data is an object".into())) };
    c.claim(&format!("workspace-events:{project}"))?;
    let seq = take(c, project, 1)?;
    data.insert("actor".into(), actor.into());
    c.execute(
        "INSERT INTO project_events (project_id, seq, at, kind, subject, data) VALUES (?, ?, ?, ?, ?, ?)",
        params![project, seq, at, kind.as_str(), subject, Value::Object(data).to_string()],
    )?;
    c.wake(crate::feed::SEQ_CHANNEL);
    Ok(seq)
}

/// Who did it, as an event says: the person, or the operator.
pub(crate) fn actor_of(scope: Scope<'_>) -> &str {
    match scope {
        Scope::All => "operator",
        Scope::Member(user) => user,
    }
}

/// A project's events go with it for good (it isn't kept any more).
pub(crate) fn forget(c: &Conn<'_>, project: &str) -> Result<()> {
    c.execute("DELETE FROM project_events WHERE project_id = ?", [project])?;
    c.execute("DELETE FROM project_event_heads WHERE project_id = ?", [project])?;
    Ok(())
}

/// The kind of the latest event about `subject` in `project`.
pub(crate) fn last_about(c: &Conn<'_>, project: &str, subject: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT kind FROM project_events WHERE project_id = ? AND subject = ? ORDER BY seq DESC LIMIT 1", [project, subject], |r| r.get(0)).optional()?)
}

/// `GET …/events?after=&limit=&kinds=&latest=`.
#[derive(Debug, Default, Deserialize)]
pub struct EventsQuery {
    pub after: Option<i64>,
    pub limit: Option<i64>,
    /// Comma-separated kinds, or a family as `member.*`.
    pub kinds: Option<String>,
    /// `1`: no events, the cursor at the head (a reader that starts from now). Never with `after`.
    pub latest: Option<u8>,
}

#[derive(Debug, Serialize)]
pub struct FeedEvent {
    pub seq: i64,
    pub at: i64,
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Serialize)]
pub struct EventPage {
    pub events: Vec<FeedEvent>,
    /// The cursor for the next call (`after`): past every row read, those a filter left out too.
    pub next: i64,
}

pub const LIMIT: i64 = 100;
pub const LIMIT_MAX: i64 = 500;

/// `kinds=` as kinds: each exact, or a family (`member.*`); 400 for one that isn't.
fn parse_kinds(kinds: Option<&str>) -> Result<Vec<Kind>> {
    let Some(kinds) = kinds.map(str::trim).filter(|k| !k.is_empty()) else { return Ok(KINDS.to_vec()) };
    let mut out = Vec::new();
    for k in kinds.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        let matched: Vec<Kind> = match k.strip_suffix(".*") {
            Some(family) => KINDS.iter().copied().filter(|x| x.as_str().split_once('.').is_some_and(|(f, _)| f == family)).collect(),
            None => KINDS.iter().copied().filter(|x| x.as_str() == k).collect(),
        };
        if matched.is_empty() {
            return Err(Error::BadRequest(format!("no event kind {k}: {}", KINDS.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", "))));
        }
        for m in matched {
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    Ok(out)
}

impl Workspace {
    /// `project`'s events after a cursor, in commit order, for whoever `scope` lets see it (a
    /// project they don't reach is a 404, as its members are). An invite's address only when
    /// `emails` (the caller manages the project's members).
    pub fn events(&self, scope: Scope<'_>, project: &str, q: EventsQuery, emails: bool) -> Result<EventPage> {
        let latest = match (q.latest, q.after) {
            (None, _) => false,
            (Some(1), None) => true,
            (Some(1), Some(_)) => return Err(Error::BadRequest("latest=1 starts from now: leave out after".into())),
            (Some(_), _) => return Err(Error::BadRequest("latest is 1 or left out".into())),
        };
        let kinds = parse_kinds(q.kinds.as_deref())?;
        let limit = q.limit.unwrap_or(LIMIT).clamp(1, LIMIT_MAX);
        let after = q.after.unwrap_or(0).max(0);
        let sql = format!(
            "SELECT seq, at, kind, data FROM project_events WHERE project_id = ? AND seq > ? AND seq <= ? AND kind IN ({}) ORDER BY seq LIMIT ?",
            vec!["?"; kinds.len()].join(", ")
        );
        let (head, rows) = self.db.read(|c| {
            owner_of(c, scope, project)?;
            // The head first: every row at or below it committed with it, so a page that stops
            // short of `limit` may move the cursor to the head, past rows the filter left out.
            let head: i64 = c.query_row("SELECT seq FROM project_event_heads WHERE project_id = ?", [project], |r| r.get(0)).optional()?.unwrap_or(0);
            if latest {
                return Ok::<_, Error>((head, vec![]));
            }
            let mut args = vec![code_sql::Value::Text(project.into()), code_sql::Value::Int(after), code_sql::Value::Int(head)];
            args.extend(kinds.iter().map(|k| code_sql::Value::Text(k.as_str().into())));
            args.push(code_sql::Value::Int(limit));
            let rows: Vec<(i64, i64, String, String)> = c.query(&sql, &args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok((head, rows))
        })?;
        if latest {
            return Ok(EventPage { events: vec![], next: head });
        }
        let next = match rows.last() {
            Some((seq, ..)) if rows.len() as i64 == limit => *seq,
            _ => head.max(after),
        };
        let events = rows
            .into_iter()
            .map(|(seq, at, kind, data)| {
                let mut data: Value = serde_json::from_str(&data).unwrap_or_else(|_| Value::Object(Map::new()));
                if !emails && let Some(o) = data.as_object_mut() {
                    o.remove("email");
                }
                FeedEvent { seq, at, kind, data }
            })
            .collect();
        Ok(EventPage { events, next })
    }
}

/// A resource's provisioning (docs/workspace.md, "Provisioning").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provisioning {
    /// Its product is still making it (a repo importing, a service's first deploy).
    Creating,
    /// It's up: nothing is kept of it any more.
    Ready,
    /// Its product gave up, with why.
    Failed,
}

impl Provisioning {
    pub fn as_str(self) -> &'static str {
        match self {
            Provisioning::Creating => "creating",
            Provisioning::Ready => "ready",
            Provisioning::Failed => "failed",
        }
    }
}

/// What a project's resource shows while it isn't ready (`Resource::provisioning`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvisioningState {
    pub state: Provisioning,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub at: i64,
}

/// The longest provisioning error kept, in characters.
const ERROR_MAX: usize = 500;

pub(crate) fn provisioning_of(c: &Conn<'_>, kind: &str, r#ref: &str) -> Result<Option<ProvisioningState>> {
    let row: Option<(String, Option<String>, i64)> = c.query_row("SELECT state, error, at FROM provisioning WHERE kind = ? AND ref = ?", [kind, r#ref], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    Ok(row.map(|(state, error, at)| ProvisioningState { state: if state == "failed" { Provisioning::Failed } else { Provisioning::Creating }, error, at }))
}

impl Workspace {
    /// Part of a resource changed state in its product (docs/workspace.md, "Parts of a resource"):
    /// a `resource.changed` event in every project whose canvas it's on, `data` as the product says
    /// it (`part` and `id` name the part; never a secret). Nothing is kept here: the product's own
    /// status is the truth, and a follower reads it again on this event. A product calls it from a
    /// change it saw (a broadcast is fine as the trigger: what it triggers is durable).
    pub fn resource_changed(&self, kind: crate::Kind, r#ref: &str, data: Value) -> Result<()> {
        let Value::Object(mut data) = data else { return Err(Error::Internal("a change's data is an object".into())) };
        let k = kind.as_str();
        let on = |c: &Conn<'_>| -> Result<Vec<String>> { Ok(c.query(CANVASES, [k, r#ref], |r| r.get(0))?) };
        // Most resources are on no canvas: nothing to write.
        if self.db.read(|c| on(c))?.is_empty() {
            return Ok(());
        }
        data.insert("kind".into(), k.into());
        data.insert("ref".into(), r#ref.into());
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            for p in on(c)? {
                emit(c, &p, now, Kind::ResourceChanged, &format!("{k}:{ref}"), "roll", Value::Object(data.clone()))?;
            }
            Ok(())
        })
    }

    /// A resource's provisioning flipped (docs/workspace.md, "Provisioning"): kept while it isn't
    /// ready, and a `resource.state` event in every project whose canvas it's on, in one write.
    /// Telling the same state twice changes nothing, so a product may tell it on every step.
    pub fn provisioning(&self, kind: crate::Kind, r#ref: &str, state: Provisioning, error: Option<&str>) -> Result<()> {
        let k = kind.as_str();
        let error: Option<String> = match state {
            Provisioning::Failed => Some(error.unwrap_or("its product gave no reason").chars().take(ERROR_MAX).collect()),
            _ => None,
        };
        let same = |c: &Conn<'_>| -> Result<bool> {
            let now = provisioning_of(c, k, r#ref)?;
            Ok(match (&now, state) {
                (None, Provisioning::Ready) => true,
                (Some(p), s) => p.state == s && p.error == error,
                (None, _) => false,
            })
        };
        // Most tellings are the same as before (a step, a retry): read first, write only a flip.
        if self.db.read(|c| same(c))? {
            return Ok(());
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if same(c)? {
                return Ok(());
            }
            match state {
                Provisioning::Ready => {
                    c.execute("DELETE FROM provisioning WHERE kind = ? AND ref = ?", [k, r#ref])?;
                }
                _ => {
                    c.execute(
                        "INSERT INTO provisioning (kind, ref, state, error, at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (kind, ref) DO UPDATE SET state = excluded.state, error = excluded.error, at = excluded.at",
                        params![k, r#ref, state.as_str(), error, now],
                    )?;
                }
            }
            let projects: Vec<String> = c.query(CANVASES, [k, r#ref], |r| r.get(0))?;
            for p in projects {
                let data = serde_json::json!({ "kind": k, "ref": r#ref, "state": state.as_str(), "error": error });
                emit(c, &p, now, Kind::ResourceState, &format!("{k}:{ref}"), "roll", data)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_parse_exactly_or_by_family() {
        assert_eq!(parse_kinds(None).unwrap().len(), KINDS.len());
        assert_eq!(parse_kinds(Some("invite.*, member.role_changed")).unwrap(), vec![Kind::InviteSent, Kind::InviteAccepted, Kind::InviteRevoked, Kind::MemberRoleChanged]);
        assert!(parse_kinds(Some("member")).is_err());
        assert!(parse_kinds(Some("nope.*")).is_err());
    }
}
