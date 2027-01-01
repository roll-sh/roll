//! The live feed (docs/workspace.md, "The live feed"): every project's events in one sequence, for
//! whoever follows all the projects they reach at once (the dashboard, roll MCP's
//! `workspace.change`).
//!
//! - **The sequencer.** A write records its events with the project's own `seq` only
//!   ([`crate::events::emit`]); nothing it holds spans projects. One node at a time (the lease
//!   holder of `singleton:workspace:feed`, [`Workspace::run_feed_jobs`]) stamps committed rows with
//!   the next `gseq` in one serialized write per pass ([`Workspace::sequence`]), woken by the
//!   writes' commits. Only it gives `gseq` out, so readers see stamped rows in `gseq` order with no
//!   gap; a project's rows are stamped in `seq` order.
//! - **One reader per node** ([`Hub`]): it reads what's newly stamped once per wake and hands it to
//!   the node's open streams in memory. Each stream keeps only the projects its caller reaches, and
//!   reads the table itself only to catch up (a cursor from before, a lag), limited to those
//!   projects.
//! - **The caller as they are now.** Before a stream hands anything over, and every 15 s, it asks
//!   again whether its session or token still works and what its grant allows
//!   ([`Viewer::refresh`]); one that doesn't any more ends with a `reset`.
//! - **Cursors are opaque** ([`Workspace::seal`]): a keyed permutation of `gseq`, never the
//!   platform's count. Events of high-volume kinds older than [`KEEP_DAYS`] are deleted
//!   ([`Workspace::prune`]); a cursor from before what's kept, or ahead of the head, is answered
//!   `resync` with the head.

use crate::events::{self, LIMIT, LIMIT_MAX, Provisioning};
use crate::{Actor, Error, Result, Scope, Workspace};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

/// The live feed's head row in `project_event_heads` (no project id can be it).
pub(crate) const FEED_HEAD: &str = "*";
/// The highest `gseq` pruned: a cursor below it may have missed something.
const FLOOR: &str = "*floor";
/// A write's commit wakes the sequencer on this channel.
pub(crate) const SEQ_CHANNEL: &str = "roll_workspace_seq";
/// The sequencer's commit wakes every node's reader on this channel.
pub(crate) const FEED_CHANNEL: &str = "roll_workspace_feed";
/// Rows the sequencer stamps in one write.
const STAMP_BATCH: i64 = 1000;
/// How long the high-volume kinds (`resource.*`, `project.updated`) are kept. Who holds a role
/// (`member.*`, `group.*`, `invite.*`) is kept for the members' history.
pub const KEEP_DAYS: i64 = 30;
/// A resource `creating` longer than this is asked about ([`Workspace::sweep_provisioning`]).
pub const STUCK_MS: i64 = 10 * 60_000;
/// How often a stream asks again whether its credential works, with nothing to hand over.
pub const CHECK_EVERY: Duration = Duration::from_secs(15);
/// How often a stream reads again everything its caller reaches (an org's or a group's change
/// reaches it without an event of the project's).
const REACH_EVERY: Duration = Duration::from_secs(60);
/// What the node's reader reads in one go.
const HUB_PAGE: i64 = 500;
/// The kinds a person's own loss of a project is told by.
const LOSS: &[&str] = &["member.removed", "member.deactivated", "project.deleted", "group.role_removed", "project.updated"];

pub(crate) const SCHEMA: &str = "
CREATE INDEX IF NOT EXISTS project_events_gseq ON project_events (gseq);
CREATE INDEX IF NOT EXISTS project_events_project_gseq ON project_events (project_id, gseq);
CREATE INDEX IF NOT EXISTS project_events_subject_gseq ON project_events (subject, gseq);
CREATE INDEX IF NOT EXISTS project_events_kind_gseq ON project_events (kind, gseq);
CREATE INDEX IF NOT EXISTS project_events_unstamped ON project_events (project_id, seq) WHERE gseq IS NULL;
CREATE TABLE IF NOT EXISTS feed_state (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
";

/// What [`Workspace::new`] adds after the tables.
pub(crate) fn migrate(db: &code_sql::Db) -> Result<()> {
    db.add_column("project_events", "gseq", "INTEGER")?;
    db.ensure_schema(SCHEMA)?;
    db.ensure_schema(events::PROVISIONING_SCHEMA)?;
    // When the sweep last asked its product about it (`at` stays when it started).
    db.add_column("provisioning", "asked", "INTEGER")?;
    Ok(())
}

/// `GET /v1/workspace/feed?after=&limit=&latest=`.
#[derive(Debug, Default, Deserialize)]
pub struct FeedQuery {
    /// An opaque cursor from this feed (`next`, an event's `cursor`).
    pub after: Option<String>,
    pub limit: Option<i64>,
    /// `1`: no events, the cursor at the head. Never with `after`.
    pub latest: Option<u8>,
}

/// One event of the live feed.
#[derive(Clone, Debug, Serialize)]
pub struct LiveEvent {
    /// Where a follower resumes after this event (opaque).
    pub cursor: String,
    pub project: String,
    pub at: i64,
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Serialize)]
pub struct LivePage {
    pub events: Vec<LiveEvent>,
    /// The cursor for the next call: past every row read, those the caller doesn't see too.
    pub next: String,
}

/// A stamped row, as the node's reader hands it to streams.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    gseq: i64,
    project: String,
    at: i64,
    kind: String,
    subject: Option<String>,
    data: String,
}

const ROW_COLUMNS: &str = "gseq, project_id, at, kind, subject, data";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row { gseq: r.get(0)?, project: r.get(1)?, at: r.get(2)?, kind: r.get(3)?, subject: r.get(4)?, data: r.get(5)? })
}

impl Row {
    fn data(&self) -> Value {
        serde_json::from_str(&self.data).unwrap_or_else(|_| Value::Object(Map::new()))
    }
}

/// Whether a session still works ([`Workspace::set_sessions`], roll accounts behind it).
pub trait Sessions: Send + Sync {
    /// `Ok(false)`: signed out, revoked or expired. `Err`: couldn't tell (asked again later).
    fn session_live(&self, user: &str, session: &str) -> std::result::Result<bool, String>;
    /// Whether `user` is an admin now (an admin's session reads as the operator).
    fn is_admin(&self, user: &str) -> std::result::Result<bool, String>;
}

/// What a product says of a resource it's making ([`Workspace::probe`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// It can't tell now.
    Unknown,
    Creating,
    Ready,
    Failed(String),
    /// It doesn't have it.
    Gone,
}

pub type ProbeFn = Arc<dyn Fn(&str) -> Probe + Send + Sync>;

/// The credential a feed reader came with, asked about again as it reads
/// ([`Viewer::refresh`]).
#[derive(Clone, Debug)]
pub enum Credential {
    /// The operator's own (no grant): always.
    Operator,
    /// A signed-in person's session; `admin`: they were an admin when it opened (reading as the
    /// operator), asked again as it reads.
    Session { user: String, session: String, admin: bool },
    /// A token (`tok_…`), a person's or the operator's.
    Token { grant: String },
}

impl Credential {
    /// What the open streams are counted by (a leaked token never holds a person's own tabs out).
    pub fn key(&self) -> String {
        match self {
            Credential::Operator => "operator".into(),
            Credential::Session { session, .. } => format!("session:{session}"),
            Credential::Token { grant } => format!("grant:{grant}"),
        }
    }
}

/// Which projects a reader sees, read with its grant as it is now.
#[derive(Clone, Debug)]
enum Reach {
    /// The operator's scope (every project): whether each project exists, remembered; what the
    /// grant allows of it is asked every time.
    All(HashMap<String, bool>),
    /// A person's: the projects they reach and their grant reads, and whether they manage each.
    Some(HashMap<String, bool>),
}

/// A reader of the live feed: who they are, their credential, and what they reach now.
#[derive(Clone, Debug)]
pub struct Viewer {
    actor: Actor,
    credential: Credential,
    reach: Reach,
    /// Their orgs and groups: what makes a new project theirs without an event naming them.
    orgs: HashSet<String>,
    groups: HashSet<String>,
}

impl Viewer {
    pub fn new(actor: Actor, credential: Credential) -> Viewer {
        let reach = if actor.user.is_some() { Reach::Some(HashMap::new()) } else { Reach::All(HashMap::new()) };
        Viewer { actor, credential, reach, orgs: HashSet::new(), groups: HashSet::new() }
    }

    pub fn credential(&self) -> &Credential {
        &self.credential
    }

    /// Whether events about the reader's own loss of a project need no rule of that project's: a
    /// session's rules are its memberships, which that loss just took away. A token's must still
    /// read the project.
    fn own_rules(&self) -> bool {
        matches!(self.credential, Credential::Session { .. } | Credential::Operator)
    }

    /// Ask again whether the credential works and what its grant allows (never remembered). `false`:
    /// it doesn't any more. A lookup that fails keeps what was known (tried again next time).
    pub fn refresh(&mut self, ws: &Workspace) -> bool {
        match &self.credential {
            Credential::Operator => true,
            Credential::Session { user, session, admin } => {
                if let Some(s) = ws.sessions.get() {
                    if let Ok(false) = s.session_live(user, session) {
                        return false;
                    }
                    // An admin who isn't any more (or a person made one): what this stream reads
                    // as changed, so it ends and the reconnect is decided again.
                    if let Ok(now) = s.is_admin(user)
                        && now != *admin
                    {
                        return false;
                    }
                }
                // An admin acting as the operator has no rules of their own to read again.
                if self.actor.user.is_none() {
                    return true;
                }
                match ws.grants.get() {
                    Some(g) => match g.try_session(user) {
                        Ok(None) => return false,
                        Ok(Some(gr)) => self.actor.grant = Some((*gr.scope).clone()),
                        Err(_) => {}
                    },
                    // Without roll-access (a node on its own in tests): the memberships' rules.
                    None => {
                        if let Ok(m) = ws.memberships_of(user) {
                            self.actor.grant = Some(roll_auth::roles::session_scope(&m));
                        }
                    }
                }
                true
            }
            Credential::Token { grant } => {
                let Some(g) = ws.grants.get() else { return true };
                match g.try_grant(grant) {
                    Ok(None) => false,
                    Ok(Some(gr)) => {
                        if gr.user.is_some() {
                            match g.try_within(&gr) {
                                Ok(None) => return false,
                                Ok(Some(s)) => self.actor.session = Some((*s.scope).clone()),
                                Err(_) => {}
                            }
                        }
                        self.actor.grant = Some((*gr.scope).clone());
                        true
                    }
                    Err(_) => true,
                }
            }
        }
    }

    /// Everything the reader reaches, read again (and the orgs and groups that can bring more).
    fn reach_all(&mut self, c: &Conn<'_>) -> Result<()> {
        let Some(user) = self.actor.user.clone() else {
            self.reach = Reach::All(HashMap::new());
            return Ok(());
        };
        // As `Workspace::list` reads them: their own, their groups', their orgs' (a base of `none`
        // reaches nothing).
        let projects: Vec<String> = c.query(
            "SELECT project_id FROM members WHERE user_id = ?1 UNION \
             SELECT gr.project_id FROM group_members gm JOIN group_roles gr ON gr.group_id = gm.group_id WHERE gm.user_id = ?1 UNION \
             SELECT p.id FROM org_members om JOIN orgs o ON o.id = om.org_id JOIN projects p ON p.owner = om.org_id WHERE om.user_id = ?1 AND (om.role <> 'member' OR o.base_project <> 'none')",
            [user.as_str()],
            |r| r.get(0),
        )?;
        let mut reach = HashMap::new();
        for p in projects {
            if self.actor.allowed(&p, roll_auth::scope::Action::Read) {
                let manages = self.actor.manages(&p);
                reach.insert(p, manages);
            }
        }
        self.reach = Reach::Some(reach);
        self.orgs = c.query("SELECT org_id FROM org_members WHERE user_id = ?", [user.as_str()], |r| r.get(0))?.into_iter().collect();
        self.groups = c.query("SELECT group_id FROM group_members WHERE user_id = ?", [user.as_str()], |r| r.get(0))?.into_iter().collect();
        Ok(())
    }

    /// One project's answer, read again.
    fn recheck(&mut self, c: &Conn<'_>, project: &str) {
        let scope = self.actor.scope();
        let exists = crate::owner_of(c, scope, project).is_ok();
        let sees = exists && self.actor.allowed(project, roll_auth::scope::Action::Read);
        let manages = sees && self.actor.manages(project);
        match &mut self.reach {
            Reach::All(memo) => {
                memo.insert(project.to_string(), exists);
            }
            Reach::Some(map) => {
                if sees {
                    map.insert(project.to_string(), manages);
                } else {
                    map.remove(project);
                }
            }
        }
    }

    /// Whether the reader sees `project` (and manages it): in what they reach as last read, and
    /// what their grant allows as last refreshed (asked every time: a token narrowed or an elevation
    /// over stops at once, never at the next full read).
    fn sees(&mut self, c: &Conn<'_>, project: &str) -> Option<bool> {
        let reached = match &mut self.reach {
            Reach::Some(map) => map.contains_key(project),
            Reach::All(memo) => *memo.entry(project.to_string()).or_insert_with(|| crate::owner_of(c, Scope::All, project).is_ok()),
        };
        (reached && self.actor.allowed(project, roll_auth::scope::Action::Read)).then(|| self.actor.manages(project))
    }

    /// Whether the reader is known to reach `project`, with no read (the operator: always asked).
    fn known(&self, project: &str) -> bool {
        match &self.reach {
            Reach::All(_) => true,
            Reach::Some(map) => map.contains_key(project),
        }
    }

    /// Whether the reader is in the group an event is about. An org's people (`org_shares`) are found
    /// by the org: their group is made as the org is first shared with, after this stream began.
    fn in_group(&self, d: &Value) -> bool {
        let s = |k: &str| d.get(k).and_then(Value::as_str);
        s("group").is_some_and(|g| self.groups.contains(g)) || s("org").is_some_and(|o| self.orgs.contains(o))
    }

    /// Whether an event of a project the reader doesn't reach yet can make it theirs: what a stream
    /// asks about again, no more (a project made in someone else's namespace never is).
    fn may_gain(&self, r: &Row) -> bool {
        let Some(user) = self.actor.user.as_deref() else { return false };
        let d = r.data();
        let s = |k: &str| d.get(k).and_then(Value::as_str);
        match r.kind.as_str() {
            "project.created" | "project.restored" | "project.updated" => s("owner").is_some_and(|o| o == user || self.orgs.contains(o)) || r.kind == "project.restored",
            "member.added" | "member.role_changed" | "invite.accepted" => s("user") == Some(user),
            "group.role_set" => self.in_group(&d),
            _ => false,
        }
    }

    /// Whether `r` is the reader's own removal (or deactivation) from its project.
    fn own_removal(&self, r: &Row) -> bool {
        matches!(r.kind.as_str(), "member.removed" | "member.deactivated") && self.actor.user.is_some() && r.subject.as_deref() == self.actor.user.as_deref()
    }

    /// Whether `r` is about the reader losing its project (handed over even once it's lost).
    fn loss(&self, r: &Row) -> bool {
        if !LOSS.contains(&r.kind.as_str()) {
            return false;
        }
        match r.kind.as_str() {
            "member.removed" | "member.deactivated" => r.subject.as_deref() == self.actor.user.as_deref(),
            "group.role_removed" => self.in_group(&r.data()),
            "project.updated" => r.data().get("owner").is_some(),
            _ => true,
        }
    }

    fn event(&self, ws: &Workspace, r: &Row, manages: bool) -> Result<LiveEvent> {
        let mut data = r.data();
        if !manages && let Some(o) = data.as_object_mut() {
            o.remove("email");
        }
        Ok(LiveEvent { cursor: ws.seal(r.gseq)?, project: r.project.clone(), at: r.at, kind: r.kind.clone(), data })
    }
}

/// What a stream hands over next.
pub enum Out {
    Event(LiveEvent),
    /// Start again from `next` (the head): a cursor this feed can't follow (`resync`), or a
    /// credential that doesn't work any more (`credential`, and the stream ends).
    Reset { code: &'static str, next: String },
}

/// The node's one reader of newly stamped rows, handing them to its streams.
pub(crate) struct Hub {
    tx: tokio::sync::broadcast::Sender<Arc<Vec<Row>>>,
    running: AtomicBool,
    high: AtomicI64,
}

impl Hub {
    pub(crate) fn new() -> Hub {
        Hub { tx: tokio::sync::broadcast::channel(256).0, running: AtomicBool::new(false), high: AtomicI64::new(0) }
    }
}

/// One round of the cursors' permutation: HMAC-SHA256 of the round and a half, keyed.
fn round(key: &[u8; 32], i: u8, half: u32) -> u32 {
    let mut msg = [0u8; 5];
    msg[0] = i;
    msg[1..].copy_from_slice(&half.to_be_bytes());
    let t = roll_crypto::hmac::sha256(key, &msg);
    u32::from_be_bytes([t[0], t[1], t[2], t[3]])
}

impl Workspace {
    /// The key cursors are made with: one per deployment, made by the first node that needs it.
    pub(crate) fn feed_key(&self) -> Result<[u8; 32]> {
        if let Some(k) = self.feed_key.get() {
            return Ok(*k);
        }
        let read = |c: &Conn<'_>| -> Result<Option<String>> { Ok(c.query_row("SELECT value FROM feed_state WHERE name = 'cursor_key'", (), |r| r.get(0)).optional()?) };
        let hex_key = match self.db.read(|c| read(c))? {
            Some(k) => k,
            None => {
                let mut b = [0u8; 32];
                getrandom::fill(&mut b).map_err(|e| Error::Internal(format!("randomness: {e}")))?;
                let fresh = hex::encode(b);
                self.db.write(|c| {
                    c.execute("INSERT INTO feed_state (name, value) VALUES ('cursor_key', ?) ON CONFLICT (name) DO NOTHING", [fresh.as_str()])?;
                    read(c)
                })?
                .ok_or_else(|| Error::Internal("the feed's key vanished".into()))?
            }
        };
        let mut k = [0u8; 32];
        hex::decode_to_slice(&hex_key, &mut k).map_err(|_| Error::Internal("the feed's key isn't hex".into()))?;
        let _ = self.feed_key.set(k);
        Ok(k)
    }

    /// `gseq` as a cursor: a keyed permutation (four Feistel rounds of HMAC-SHA256), so a cursor
    /// says nothing of how many events the platform has.
    pub(crate) fn seal(&self, gseq: i64) -> Result<String> {
        let key = self.feed_key()?;
        let v = gseq as u64;
        let (mut l, mut r) = ((v >> 32) as u32, v as u32);
        for i in 0..4 {
            let next = l ^ round(&key, i, r);
            l = r;
            r = next;
        }
        Ok(format!("w1{l:08x}{r:08x}"))
    }

    fn unseal(&self, cursor: &str) -> Result<Option<i64>> {
        let key = self.feed_key()?;
        let Some(h) = cursor.strip_prefix("w1").filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())) else { return Ok(None) };
        let (mut l, mut r) = (u32::from_str_radix(&h[..8], 16).unwrap_or(0), u32::from_str_radix(&h[8..], 16).unwrap_or(0));
        // Each round undone: (l, r) was (r0, l0 ^ F(r0)).
        for i in (0..4).rev() {
            let prev = r ^ round(&key, i, l);
            r = l;
            l = prev;
        }
        let v = ((l as u64) << 32 | r as u64) as i64;
        Ok((v >= 0).then_some(v))
    }

    fn head_row(c: &Conn<'_>, name: &str) -> Result<i64> {
        Ok(c.query_row("SELECT seq FROM project_event_heads WHERE project_id = ?", [name], |r| r.get(0)).optional()?.unwrap_or(0))
    }

    /// Where `cursor` is, if this feed can follow it: `Resync` with the head for one it can't (made
    /// up, from before what's kept, or ahead of the head after a restore).
    fn position(&self, c: &Conn<'_>, cursor: &str) -> Result<i64> {
        let head = Self::head_row(c, FEED_HEAD)?;
        match self.unseal(cursor)? {
            Some(n) if n >= Self::head_row(c, FLOOR)? && n <= head => Ok(n),
            _ => Err(Error::Resync(self.seal(head)?)),
        }
    }

    // ── the sequencer ──

    /// Stamp every committed, unstamped event with the next `gseq`, a batch a write (claimed, so a
    /// second sequencer waits rather than racing). The rows a write reads are committed (a
    /// project's in `seq` order), so they're stamped in it. How many it stamped.
    pub fn sequence(&self) -> Result<usize> {
        let mut total = 0;
        loop {
            let n = self.db.write(|c| {
                c.claim("workspace-feed-sequencer")?;
                let rows: Vec<(String, i64)> = c.query("SELECT project_id, seq FROM project_events WHERE gseq IS NULL ORDER BY project_id, seq LIMIT ?", [STAMP_BATCH], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if rows.is_empty() {
                    return Ok::<_, Error>(0);
                }
                let head = events::take(c, FEED_HEAD, rows.len() as i64)?;
                let first = head - rows.len() as i64 + 1;
                for (i, (project, seq)) in rows.iter().enumerate() {
                    c.execute("UPDATE project_events SET gseq = ? WHERE project_id = ? AND seq = ?", params![first + i as i64, project, seq])?;
                }
                c.wake(FEED_CHANNEL);
                Ok(rows.len())
            })?;
            total += n;
            if (n as i64) < STAMP_BATCH {
                return Ok(total);
            }
        }
    }

    /// Delete the high-volume kinds older than [`KEEP_DAYS`] (`resource.*`, `project.updated`) and
    /// raise the floor past them. How many went.
    pub fn prune(&self, now: i64) -> Result<usize> {
        let before = now - KEEP_DAYS * 86_400_000;
        self.db.write(|c| {
            c.claim("workspace-feed-sequencer")?;
            let filter = "at < ? AND gseq IS NOT NULL AND (kind LIKE 'resource.%' OR kind = 'project.updated')";
            let top: Option<i64> = c.query_row(&format!("SELECT MAX(gseq) FROM project_events WHERE {filter}"), [before], |r| r.get(0))?;
            let Some(top) = top else { return Ok(0) };
            let n = c.execute(&format!("DELETE FROM project_events WHERE {filter}"), [before])?;
            if Self::head_row(c, FLOOR)? < top {
                c.execute("INSERT INTO project_event_heads (project_id, seq) VALUES (?, ?) ON CONFLICT (project_id) DO UPDATE SET seq = excluded.seq", params![FLOOR, top])?;
            }
            Ok(n)
        })
    }

    /// Ask each product about the resources `creating` longer than [`STUCK_MS`] (a tell that was
    /// lost: a crash between its commit and the tell): clear what's ready or gone (a
    /// `resource.state` event, so its card moves), say what failed, and ask again a while later
    /// about the rest (when it started stays as it was). How many it settled.
    pub fn sweep_provisioning(&self, now: i64) -> Result<usize> {
        let stuck: Vec<(String, String)> = self.db.read(|c| {
            c.query(
                "SELECT kind, ref FROM provisioning WHERE state = 'creating' AND at < ?1 AND (asked IS NULL OR asked < ?1) ORDER BY at LIMIT 100",
                [now - STUCK_MS],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })?;
        let mut settled = 0;
        for (kind, r#ref) in stuck {
            let Ok(k) = crate::Kind::parse(&kind) else { continue };
            let probe = self.probes.read().expect("probes").get(k.as_str()).cloned();
            let answer = probe.map_or(Probe::Unknown, |p| p(&r#ref));
            match answer {
                // Gone: nothing to make any more; its card stops saying it's being made.
                Probe::Ready | Probe::Gone => self.provisioning(k, &r#ref, Provisioning::Ready, None)?,
                Probe::Failed(e) => self.provisioning(k, &r#ref, Provisioning::Failed, Some(&e))?,
                Probe::Creating | Probe::Unknown => {
                    self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE provisioning SET asked = ? WHERE kind = ? AND ref = ? AND state = 'creating'", params![now, kind, r#ref])?))?;
                    continue;
                }
            }
            settled += 1;
        }
        Ok(settled)
    }

    /// How a product answers [`Workspace::sweep_provisioning`] for its kind.
    pub fn probe(&self, kind: crate::Kind, f: ProbeFn) {
        self.probes.write().expect("probes").insert(kind.as_str(), f);
    }

    /// Who tells a stream whether a session still works (roll accounts, set once by rolld).
    pub fn set_sessions(&self, s: Arc<dyn Sessions>) {
        let _ = self.sessions.set(s);
    }

    /// Run the sequencer, the pruning and the provisioning sweep while `holds` (the lease of
    /// `singleton:workspace:feed`; a node on its own holds it). Woken by every write's commit, with
    /// a 2 s backstop. Nothing without a runtime.
    pub fn run_feed_jobs(self: &Arc<Self>, holds: Arc<dyn Fn() -> bool + Send + Sync>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(self);
        let mut worker = self.db.worker(SEQ_CHANNEL);
        rt.spawn(async move {
            let (mut pruned, mut swept) = (0i64, 0i64);
            loop {
                let Some(ws) = weak.upgrade() else { return };
                let holds = holds.clone();
                let ran = tokio::task::spawn_blocking(move || {
                    if !holds() {
                        return Ok::<_, Error>((pruned, swept));
                    }
                    ws.sequence()?;
                    let now = ws.db.now_ms()?;
                    if now - pruned > 10 * 60_000 {
                        ws.prune(now)?;
                        pruned = now;
                    }
                    if now - swept > 60_000 {
                        ws.sweep_provisioning(now)?;
                        swept = now;
                    }
                    Ok((pruned, swept))
                })
                .await;
                match ran {
                    Ok(Ok(at)) => (pruned, swept) = at,
                    Ok(Err(e)) => tracing::warn!(error = %e, "workspace live feed: the sequencer"),
                    Err(e) => tracing::warn!(error = %e, "workspace live feed: the sequencer stopped"),
                }
                worker.wait(Duration::from_secs(2)).await;
            }
        });
    }

    // ── reading ──

    /// A page of the live feed for `viewer` after `q.after`, read from the table: only the
    /// projects they reach, and the events about their own loss of one.
    pub fn feed_page(&self, viewer: &mut Viewer, q: &FeedQuery) -> Result<LivePage> {
        let latest = match (q.latest, &q.after) {
            (None, _) => false,
            (Some(1), None) => true,
            (Some(1), Some(_)) => return Err(Error::BadRequest("latest=1 starts from now: leave out after".into())),
            (Some(_), _) => return Err(Error::BadRequest("latest is 1 or left out".into())),
        };
        let limit = q.limit.unwrap_or(LIMIT).clamp(1, LIMIT_MAX);
        let (events, next) = self.db.read(|c| {
            if latest {
                return Ok::<_, Error>((Vec::new(), Self::head_row(c, FEED_HEAD)?));
            }
            let after = match &q.after {
                Some(a) => self.position(c, a)?,
                None => Self::head_row(c, FLOOR)?,
            };
            viewer.reach_all(c)?;
            self.read_after(c, viewer, after, limit)
        })?;
        Ok(LivePage { events, next: self.seal(next)? })
    }

    /// The events after `after` the viewer sees, at most `limit`, and where the next read starts.
    fn read_after(&self, c: &Conn<'_>, viewer: &mut Viewer, after: i64, limit: i64) -> Result<(Vec<LiveEvent>, i64)> {
        let head = Self::head_row(c, FEED_HEAD)?;
        // What they reach: by those projects (never every tenant's rows), or all for the operator.
        let reached: Vec<Row> = match &viewer.reach {
            Reach::All(_) => c.query(&format!("SELECT {ROW_COLUMNS} FROM project_events WHERE gseq > ? AND gseq <= ? ORDER BY gseq LIMIT ?"), params![after, head, limit], row)?,
            Reach::Some(map) if map.is_empty() => Vec::new(),
            Reach::Some(map) => {
                let mut args: Vec<code_sql::Value> = map.keys().map(|p| code_sql::Value::Text(p.clone())).collect();
                let marks = vec!["?"; args.len()].join(", ");
                args.extend([code_sql::Value::Int(after), code_sql::Value::Int(head), code_sql::Value::Int(limit)]);
                c.query(&format!("SELECT {ROW_COLUMNS} FROM project_events WHERE project_id IN ({marks}) AND gseq > ? AND gseq <= ? ORDER BY gseq LIMIT ?"), &args, row)?
            }
        };
        // About them, in projects they don't reach any more: their removal, a project deleted
        // while they were in it (directly, through a group or an org).
        let about: Vec<Row> = match viewer.actor.user.clone() {
            None => Vec::new(),
            Some(user) => c.query(
                &format!(
                    "SELECT {ROW_COLUMNS} FROM project_events WHERE gseq > ?1 AND gseq <= ?2 AND ( \
                       (subject = ?3 AND kind IN ('member.removed', 'member.deactivated')) OR \
                       (kind = 'project.deleted' AND project_id IN ( \
                          SELECT project_id FROM deleted_members WHERE user_id = ?3 UNION \
                          SELECT dp.id FROM deleted_projects dp JOIN org_members om ON om.org_id = dp.owner JOIN orgs o ON o.id = om.org_id WHERE om.user_id = ?3 AND (om.role <> 'member' OR o.base_project <> 'none') UNION \
                          SELECT dg.project_id FROM deleted_group_roles dg JOIN group_members gm ON gm.group_id = dg.group_id WHERE gm.user_id = ?3))) \
                     ORDER BY gseq LIMIT ?4"
                ),
                params![after, head, user, limit],
                row,
            )?,
        };
        let bound = |rows: &[Row]| if rows.len() as i64 == limit { rows.last().map_or(head, |r| r.gseq) } else { head };
        let next = bound(&reached).min(bound(&about)).max(after);
        let mut rows: Vec<&Row> = reached.iter().chain(about.iter()).filter(|r| r.gseq <= next).collect();
        rows.sort_by_key(|r| r.gseq);
        rows.dedup_by_key(|r| r.gseq);
        let mut out = Vec::new();
        for r in rows {
            match viewer.sees(c, &r.project) {
                Some(manages) => out.push(viewer.event(self, r, manages)?),
                // Their own removal always (a session's rules were its memberships, a person's token
                // acts within them); anything else of a project they lost only while their grant
                // still reads it.
                None if viewer.loss(r) && (viewer.own_rules() || viewer.own_removal(r) || viewer.actor.allowed(&r.project, roll_auth::scope::Action::Read)) => out.push(viewer.event(self, r, false)?),
                None => {}
            }
        }
        Ok((out, next))
    }

    // ── streaming ──

    /// A stream of the live feed for `viewer` from `after` (an opaque cursor; `None`: the head),
    /// fed by the node's reader. `Reset` first when the cursor can't be followed.
    pub fn stream(self: &Arc<Self>, mut viewer: Viewer, after: Option<String>) -> Result<LiveStream> {
        let rx = self.hub.tx.subscribe();
        let mut backlog = VecDeque::new();
        let cursor = self.db.read(|c| {
            viewer.reach_all(c)?;
            let head = Self::head_row(c, FEED_HEAD)?;
            Ok::<_, Error>(match after.as_deref().map(|a| self.position(c, a)) {
                None => head,
                Some(Ok(n)) => n,
                Some(Err(Error::Resync(next))) => {
                    backlog.push_back(Out::Reset { code: "resync", next });
                    head
                }
                Some(Err(e)) => return Err(e),
            })
        })?;
        // The reader (re)starts from where this stream is, so what it reads next is what the
        // stream needs next.
        self.start_hub(cursor);
        let now = tokio::time::Instant::now();
        Ok(LiveStream { ws: self.clone(), viewer, cursor, rx, backlog, catch_up: true, ended: false, checked: now, reached: now })
    }

    fn start_hub(self: &Arc<Self>, from: i64) {
        if self.hub.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            self.hub.running.store(false, Ordering::SeqCst);
            return;
        };
        let weak = Arc::downgrade(self);
        let mut worker = self.db.worker(FEED_CHANNEL);
        rt.spawn(async move {
            let head = weak.upgrade().and_then(|ws| ws.db.read(|c| Self::head_row(c, FEED_HEAD)).ok()).unwrap_or(0);
            let start = head.min(from);
            if let Some(ws) = weak.upgrade() {
                ws.hub.high.store(start, Ordering::SeqCst);
            }
            loop {
                let Some(ws) = weak.upgrade() else { return };
                let high = ws.hub.high.load(Ordering::SeqCst);
                let w = ws.clone();
                let rows = tokio::task::spawn_blocking(move || w.db.read(|c| Ok::<_, Error>(c.query(&format!("SELECT {ROW_COLUMNS} FROM project_events WHERE gseq > ? ORDER BY gseq LIMIT ?"), params![high, HUB_PAGE], row)?))).await;
                let rows = match rows {
                    Ok(Ok(rows)) => rows,
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "workspace live feed: the node's reader");
                        Vec::new()
                    }
                    Err(_) => Vec::new(),
                };
                let full = rows.len() as i64 == HUB_PAGE;
                if let Some(last) = rows.last() {
                    ws.hub.high.store(last.gseq, Ordering::SeqCst);
                    let _ = ws.hub.tx.send(Arc::new(rows));
                }
                if full {
                    continue;
                }
                // Nobody listening: stop (the next stream starts it again).
                if ws.hub.tx.receiver_count() == 0 {
                    ws.hub.running.store(false, Ordering::SeqCst);
                    if ws.hub.tx.receiver_count() == 0 || ws.hub.running.swap(true, Ordering::SeqCst) {
                        return;
                    }
                }
                drop(ws);
                worker.wait(Duration::from_secs(5)).await;
            }
        });
    }
}

/// One open stream of the live feed ([`Workspace::stream`]).
pub struct LiveStream {
    ws: Arc<Workspace>,
    viewer: Viewer,
    cursor: i64,
    rx: tokio::sync::broadcast::Receiver<Arc<Vec<Row>>>,
    backlog: VecDeque<Out>,
    /// Read the table up to the head before following the node's reader.
    catch_up: bool,
    ended: bool,
    checked: tokio::time::Instant,
    reached: tokio::time::Instant,
}

impl LiveStream {
    /// What to hand over next; `None` once it's over.
    pub async fn next(&mut self) -> Option<Out> {
        loop {
            if let Some(o) = self.backlog.pop_front() {
                return Some(o);
            }
            if self.ended {
                return None;
            }
            if self.catch_up {
                if let Err(e) = self.read_table().await {
                    tracing::warn!(error = %e, "workspace live feed: catching up");
                    return None;
                }
                continue;
            }
            let check_at = self.checked + CHECK_EVERY;
            tokio::select! {
                got = self.rx.recv() => match got {
                    Ok(rows) => {
                        if let Err(e) = self.deliver(rows).await {
                            tracing::warn!(error = %e, "workspace live feed: handing over");
                            return None;
                        }
                    }
                    // Missed some: the table has them.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => self.catch_up = true,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                },
                _ = tokio::time::sleep_until(check_at) => {
                    if !self.check().await {
                        return self.backlog.pop_front();
                    }
                }
            }
        }
    }

    /// Ask again about the credential (and, every minute, everything it reaches).
    async fn check(&mut self) -> bool {
        let (ws, mut v, full) = (self.ws.clone(), self.viewer.clone(), self.reached.elapsed() >= REACH_EVERY);
        let r = tokio::task::spawn_blocking(move || {
            let alive = v.refresh(&ws);
            if alive && full {
                ws.db.read(|c| v.reach_all(c))?;
            }
            Ok::<_, Error>((alive, v))
        })
        .await;
        self.checked = tokio::time::Instant::now();
        match r {
            Ok(Ok((alive, v))) => {
                self.viewer = v;
                if full {
                    self.reached = self.checked;
                }
                if !alive {
                    self.end_credential();
                }
                alive
            }
            _ => true,
        }
    }

    fn end_credential(&mut self) {
        let next = self.ws.seal(self.cursor).unwrap_or_default();
        self.backlog.push_back(Out::Reset { code: "credential", next });
        self.ended = true;
    }

    /// One page from the table, the projects the reader reaches now only.
    async fn read_table(&mut self) -> Result<()> {
        let (ws, mut v, after) = (self.ws.clone(), self.viewer.clone(), self.cursor);
        let (v, events, next) = tokio::task::spawn_blocking(move || {
            if !v.refresh(&ws) {
                return Ok::<_, Error>((v, None, after));
            }
            // Everything it reaches now: a project gained meanwhile is read from the cursor too.
            let (events, next) = ws.db.read(|c| {
                v.reach_all(c)?;
                ws.read_after(c, &mut v, after, LIMIT_MAX)
            })?;
            Ok((v, Some(events), next))
        })
        .await
        .map_err(|e| Error::Internal(e.to_string()))??;
        self.viewer = v;
        self.checked = tokio::time::Instant::now();
        let Some(events) = events else {
            self.end_credential();
            return Ok(());
        };
        self.catch_up = next > self.cursor;
        self.cursor = next;
        self.backlog.extend(events.into_iter().map(Out::Event));
        Ok(())
    }

    /// A batch from the node's reader: the rows past the cursor of the projects the reader
    /// reaches, after asking again about the credential and the projects the batch may change.
    async fn deliver(&mut self, rows: Arc<Vec<Row>>) -> Result<()> {
        let fresh: Vec<Row> = rows.iter().filter(|r| r.gseq > self.cursor).cloned().collect();
        let Some(last) = fresh.last().map(|r| r.gseq) else { return Ok(()) };
        // In the order handed over: a row past one this stream hasn't read yet means a gap.
        if fresh[0].gseq > self.cursor + 1 && rows.first().is_some_and(|r| r.gseq > self.cursor + 1) {
            self.catch_up = true;
            return Ok(());
        }
        let mut recheck = HashSet::new();
        let mut relevant = false;
        for r in &fresh {
            if self.viewer.known(&r.project) {
                relevant = true;
                if self.viewer.loss(r) || r.kind.starts_with("member.") || r.kind.starts_with("group.") {
                    recheck.insert(r.project.clone());
                }
            } else if self.viewer.may_gain(r) {
                relevant = true;
                recheck.insert(r.project.clone());
            }
        }
        if !relevant {
            self.cursor = last;
            return Ok(());
        }
        let (ws, mut v) = (self.ws.clone(), self.viewer.clone());
        let (v, events) = tokio::task::spawn_blocking(move || {
            // What it reached before this batch, under the grant as it was: its loss is handed
            // over all the same (a session's rules were the membership the loss took away).
            let before: HashSet<String> = recheck.iter().filter(|p| v.known(p) && v.actor.allowed(p, roll_auth::scope::Action::Read)).cloned().collect();
            if !v.refresh(&ws) {
                return Ok::<_, Error>((v, None));
            }
            let events = ws.db.read(|c| {
                for p in &recheck {
                    v.recheck(c, p);
                }
                let mut out = Vec::new();
                for r in &fresh {
                    match v.sees(c, &r.project) {
                        Some(m) => out.push(v.event(&ws, r, m)?),
                        None if before.contains(&r.project) && v.loss(r) => out.push(v.event(&ws, r, false)?),
                        None => {}
                    }
                }
                Ok::<_, Error>(out)
            })?;
            Ok((v, Some(events)))
        })
        .await
        .map_err(|e| Error::Internal(e.to_string()))??;
        self.viewer = v;
        self.checked = tokio::time::Instant::now();
        let Some(events) = events else {
            self.end_credential();
            return Ok(());
        };
        self.cursor = last;
        self.backlog.extend(events.into_iter().map(Out::Event));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_go_both_ways_and_say_nothing_of_the_count() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("w.db")), "workspace").unwrap()).unwrap();
        for n in [0, 1, 2, 41, 1 << 33, i64::MAX] {
            let c = ws.seal(n).unwrap();
            assert_eq!(ws.unseal(&c).unwrap(), Some(n), "{c}");
        }
        assert_ne!(&ws.seal(1).unwrap()[..6], &ws.seal(2).unwrap()[..6]);
        assert_eq!(ws.unseal("w1zz").unwrap(), None);
        // Well-formed but outside what's kept: below the floor, or ahead of the head (a restored
        // database). Start again from the head.
        ws.db
            .write(|c| {
                for (row, at) in [(FEED_HEAD, 10), (FLOOR, 5)] {
                    c.execute("INSERT INTO project_event_heads (project_id, seq) VALUES (?, ?) ON CONFLICT (project_id) DO UPDATE SET seq = excluded.seq", params![row, at])?;
                }
                Ok::<_, Error>(())
            })
            .unwrap();
        let at = |n: i64| ws.db.read(|c| ws.position(c, &ws.seal(n).unwrap()));
        assert_eq!(at(7).unwrap(), 7);
        assert_eq!((at(5).unwrap(), at(10).unwrap()), (5, 10));
        for n in [4, 11, 1_000] {
            assert!(matches!(at(n), Err(Error::Resync(next)) if next == ws.seal(10).unwrap()), "{n}");
        }
    }
}
