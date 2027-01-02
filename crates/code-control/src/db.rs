//! control.db: owners, tokens, repos, changes, work items, checks. Written once in SQLite's
//! dialect through code-sql, so it lives in SQLite (one node) or Postgres (many nodes, all
//! writing at once). Code itself lives in code-store's code.db.
//!
//! Every access is a [`code_sql::Db::read`] (autocommit reads) or a [`code_sql::Db::write`] (one
//! serializable transaction, re-run on Postgres after a conflict). Anything that reads and then
//! writes on what it read (numbering, claims, queue positions) does both inside one `write`, so
//! it stays atomic with other nodes writing. Write closures only touch the database: callers act
//! (emit, cache, notify) after `write` returns.

use crate::model::*;
use anyhow::Result;
use code_sql::{Backend, Conn, OptionalExtension, Row, ToValue, params};
use serde_json::{Value, json};

/// A recorded check's promises, the bot owners to wake, and the bots' comments to post.
pub(crate) type Checked = (crate::webhooks::Promises, Vec<String>, Vec<crate::bots::comments::Kept>);

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS owners (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    bio TEXT,
    url TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS owner_tokens (
    hash TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    id TEXT,
    prefix TEXT,
    last_used_at INTEGER
);
CREATE TABLE IF NOT EXISTS repos (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    name_lower TEXT NOT NULL,
    description TEXT,
    visibility TEXT NOT NULL,
    source TEXT NOT NULL,
    default_branch TEXT NOT NULL,
    land_policy TEXT NOT NULL,
    required_checks TEXT NOT NULL DEFAULT '[]',
    github TEXT,
    import TEXT,
    next_number INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (owner_id, name_lower)
);
CREATE TABLE IF NOT EXISTS repo_redirects (
    owner_id TEXT NOT NULL,
    name_lower TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    PRIMARY KEY (owner_id, name_lower)
);
-- An owner's old names (an org renamed, docs/orgs.md): they lead to it until another owner
-- takes the name.
CREATE TABLE IF NOT EXISTS owner_redirects (
    name_lower TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL
);
-- The head a change's preview last said it regressed at (`became: regressions`, once a head).
CREATE TABLE IF NOT EXISTS preview_regressed (
    change_id TEXT PRIMARY KEY,
    head TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS changes (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    author TEXT NOT NULL,
    state TEXT NOT NULL,
    base TEXT NOT NULL,
    head TEXT NOT NULL,
    revision INTEGER NOT NULL,
    work_item TEXT,
    branch TEXT,
    github_pr INTEGER,
    github_url TEXT,
    trusted INTEGER NOT NULL DEFAULT 1,
    preview TEXT,
    landed_as TEXT,
    conflict TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (repo_id, number)
);
CREATE INDEX IF NOT EXISTS changes_repo_state ON changes (repo_id, state, number);
CREATE INDEX IF NOT EXISTS changes_branch ON changes (repo_id, branch);
CREATE INDEX IF NOT EXISTS changes_work ON changes (work_item);
-- Changesets someone who can't push wrote (MCP's lockdown, `Code::outside_at`): what a fork's
-- pull request brought in (each import's new commits), an untrusted change's own writes, and the
-- queue's tips built on one. Kept for good: a revision stays its author's after a revise.
CREATE TABLE IF NOT EXISTS outside_changesets (
    repo_id TEXT NOT NULL,
    changeset TEXT NOT NULL,
    PRIMARY KEY (repo_id, changeset)
);
CREATE TABLE IF NOT EXISTS change_revisions (
    change_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    base TEXT NOT NULL,
    head TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (change_id, revision)
);
-- What happened to a change besides its pushes and comments (its timeline): labels, draft, title,
-- the queue, closing and reopening, each with who did it (a person's owner id) and its details.
CREATE TABLE IF NOT EXISTS change_events (
    change_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    at INTEGER NOT NULL,
    by_id TEXT,
    data TEXT NOT NULL,
    PRIMARY KEY (change_id, seq)
);
CREATE TABLE IF NOT EXISTS checks (
    change_id TEXT NOT NULL,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    source TEXT NOT NULL,
    url TEXT,
    summary TEXT,
    started_at INTEGER,
    finished_at INTEGER,
    PRIMARY KEY (change_id, name)
);
-- Reports from outside roll's runner (`POST …/checks`, a host's statuses): one row per source, so
-- one never overwrites or stands for the runner's check of the same name in `checks`. Each holds
-- the change's revision it was reported for, and only rows of the current one are read.
CREATE TABLE IF NOT EXISTS check_reports (
    change_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    source TEXT NOT NULL,
    url TEXT,
    summary TEXT,
    started_at INTEGER,
    finished_at INTEGER,
    decision TEXT,
    diagnosis TEXT,
    PRIMARY KEY (change_id, source, name)
);
CREATE TABLE IF NOT EXISTS work_items (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    labels TEXT NOT NULL DEFAULT '[]',
    priority INTEGER NOT NULL,
    state TEXT NOT NULL,
    source TEXT NOT NULL,
    github_url TEXT,
    claimed_by TEXT,
    lease_until INTEGER,
    -- Length of the current lease, so heartbeats renew it by the same amount.
    lease_s INTEGER,
    -- Opened by someone who can't push (a GitHub issue): MCP's lockdown withholds its text.
    outside INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (repo_id, number)
);
CREATE INDEX IF NOT EXISTS work_repo_state ON work_items (repo_id, state, priority, created_at);
CREATE UNIQUE INDEX IF NOT EXISTS work_source ON work_items (repo_id, source) WHERE source <> 'native';
-- The merge queue. A change has at most one active entry; finished ones stay as its history.
CREATE TABLE IF NOT EXISTS queue_entries (
    id TEXT PRIMARY KEY,
    change_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    -- FIFO order within a lane (re-queueing goes to the back).
    seq INTEGER NOT NULL,
    lane TEXT NOT NULL,
    state TEXT NOT NULL,
    error TEXT,
    batch_id TEXT,
    -- While landing: the tested changeset this change lands as (crash recovery).
    landed_as TEXT,
    enqueued_by TEXT,
    enqueued_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS queue_active ON queue_entries (change_id) WHERE state NOT IN ('ejected', 'landed');
CREATE INDEX IF NOT EXISTS queue_repo ON queue_entries (repo_id, state, seq);
CREATE INDEX IF NOT EXISTS queue_change ON queue_entries (change_id, enqueued_at);
-- Per-repo queue and CI state.
CREATE TABLE IF NOT EXISTS repo_queue (
    repo_id TEXT PRIMARY KEY,
    paused INTEGER NOT NULL DEFAULT 0,
    -- Adaptive batch size (NULL: the configured maximum).
    batch_size INTEGER,
    -- The newest default-branch head whose checks all passed.
    last_green TEXT,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS audit_repo ON audit (repo_id, id);
"#;

pub struct Db {
    sql: code_sql::Db,
    /// roll CI's run records, written together.
    pub(crate) ci: crate::ci::writes::Writer,
}

pub fn now() -> i64 {
    code_store::now_ms() / 1000
}

pub fn now_ms() -> i64 {
    code_store::now_ms()
}

const REPO_COLS: &str = "r.id, r.owner_id, o.name, r.name, r.description, r.visibility, r.source, r.default_branch, \
                         r.land_policy, r.required_checks, r.github, r.import, r.created_at, r.updated_at, r.preview_rules, r.remote, o.kind, \
                         r.land_methods, r.default_land_method";

fn repo_row(r: &Row<'_>) -> code_sql::Result<RepoRow> {
    Ok(RepoRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        owner: r.get(2)?,
        name: r.get(3)?,
        description: r.get(4)?,
        visibility: Visibility::parse(&r.get::<_, String>(5)?),
        source: r.get(6)?,
        default_branch: r.get(7)?,
        land_policy: LandPolicy::parse(&r.get::<_, String>(8)?).unwrap_or(LandPolicy::PostMerge),
        required_checks: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
        github: r.get::<_, Option<String>>(10)?.and_then(|s| serde_json::from_str(&s).ok()),
        import: r.get::<_, Option<String>>(11)?.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        preview_rules: r.get::<_, Option<String>>(14)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        remote: r.get::<_, Option<String>>(15)?.and_then(|s| serde_json::from_str(&s).ok()),
        owner_kind: OwnerKind::parse(&r.get::<_, String>(16)?),
        // None stored: both, rebasing unless chosen (as every repo did before they were kept).
        land_methods: r.get::<_, Option<String>>(17)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| vec!["rebase".into(), "squash".into()]),
        default_land_method: r.get::<_, Option<String>>(18)?.unwrap_or_else(|| "rebase".into()),
    })
}

const OWNER_COLS: &str =
    "o.id, o.name, o.kind, o.display_name, o.bio, o.url, o.created_at, (SELECT COUNT(*) FROM repos r WHERE r.owner_id = o.id), o.show_usage";

fn owner_row(r: &Row<'_>) -> code_sql::Result<Owner> {
    Ok(Owner {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: OwnerKind::parse(&r.get::<_, String>(2)?),
        display_name: r.get(3)?,
        bio: r.get(4)?,
        url: r.get(5)?,
        created_at: r.get(6)?,
        repos_count: r.get::<_, i64>(7)? as u64,
        show_usage: r.get::<_, i64>(8)? != 0,
    })
}

/// What taking a repo name came to ([`Db::insert_repo`], [`Db::rename_repo`]).
#[derive(Debug, PartialEq, Eq)]
pub enum NameClaim {
    Claimed,
    /// Another repo has it.
    Taken,
    /// It's the old name of this repo (`owner/name`), which a project's `required` previews rules
    /// hold: a canvas keeps the name a repo was put on it by and follows the redirect, so taking
    /// the name would move those rules off the renamed repo's changes.
    Held(String),
}

/// The repo (`owner/name`) that `name_lower` is an old name of, other than `id`, while a project's
/// previews rules hold it ([`RepoRow::preview_rules`]).
fn held_by_old_name(c: &Conn<'_>, owner_id: &str, name_lower: &str, id: &str) -> code_sql::Result<Option<String>> {
    c.query_row(
        "SELECT o.name, r.name FROM repo_redirects d JOIN repos r ON r.id = d.repo_id JOIN owners o ON o.id = r.owner_id \
         WHERE d.owner_id = ? AND d.name_lower = ? AND d.repo_id <> ? AND r.preview_rules IS NOT NULL",
        params![owner_id, name_lower, id],
        |r| Ok(format!("{}/{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()
}

/// A change row without its checks (and repo full name), filled in by the caller.
/// `ended_at` as a change's state is written (three parameters: the new state twice, now): set as it lands
/// or closes, kept when it's written again in the state it ended in (the old row's values on the
/// right), cleared when it opens again.
const ENDED: &str = "ended_at = CASE WHEN ? IN ('landed', 'closed') THEN CASE WHEN state = ? AND ended_at IS NOT NULL THEN ended_at ELSE ? END ELSE NULL END";
/// `ended_by` beside it (three parameters: the new state twice, who): kept with `ended_at`.
const ENDED_BY: &str = "ended_by = CASE WHEN ? IN ('landed', 'closed') THEN CASE WHEN state = ? AND ended_at IS NOT NULL THEN ended_by ELSE ? END ELSE NULL END";

/// A list's title search: the title holds every word of `q` (any case, in any order, at most
/// 10 words; `%` and `_` match themselves), as GitHub's search box does once its qualifiers are out.
fn title_words(sql: &mut String, args: &mut Vec<code_sql::Value>, q: Option<&str>) {
    for word in q.unwrap_or("").split_whitespace().take(10) {
        let escaped = word.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        sql.push_str(" AND LOWER(title) LIKE ? ESCAPE '\\'");
        args.push(code_sql::Value::Text(format!("%{escaped}%")));
    }
}

/// What a repo's work list narrows to (`GET …/work`); unset fields don't narrow.
#[derive(Default)]
pub struct WorkFilter<'a> {
    /// Any of these (none: every state).
    pub states: &'a [WorkState],
    /// With this label, any case.
    pub label: Option<&'a str>,
    /// Opened by this person (a name), any case.
    pub author: Option<&'a str>,
    /// Assigned to this person (a name), any case.
    pub assignee: Option<&'a str>,
    /// Assigned to nobody.
    pub unassigned: bool,
    /// In this milestone (or none, or any).
    pub milestone: Option<crate::milestones::Narrow>,
    /// In this order (none: the board's, finished ones newest first).
    pub sort: Option<ListSort>,
    /// Rows skipped (a sorted list's next page).
    pub offset: usize,
    /// Numbered below it: the next page.
    pub before: Option<i64>,
    /// The title holds it, any case.
    pub q: Option<&'a str>,
}

/// What a list of a repo's pull requests or issues is ordered by (`?sort=&direction=`, GitHub's):
/// when it was opened (its number), last updated, or how many comments its conversation has; the
/// number breaks ties, in the same direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListSort {
    pub by: SortBy,
    pub asc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Created,
    Updated,
    Comments,
}

impl ListSort {
    /// `sort` (`created`, `updated`, `comments`) and `direction` (`desc`, the default, or `asc`).
    pub fn parse(sort: Option<&str>, direction: Option<&str>) -> std::result::Result<Option<ListSort>, String> {
        let asc = match direction {
            None | Some("desc") => false,
            Some("asc") => true,
            Some(d) => return Err(format!("direction is asc or desc, not {d:?}")),
        };
        let by = match sort {
            None if direction.is_none() => return Ok(None),
            None | Some("created") => SortBy::Created,
            Some("updated") => SortBy::Updated,
            Some("comments") => SortBy::Comments,
            Some(s) => return Err(format!("sort is created, updated or comments, not {s:?}")),
        };
        Ok(Some(ListSort { by, asc }))
    }

    /// The `ORDER BY` clause for `table`'s rows (`kind`: their comments' `subject_kind`).
    fn order(self, table: &str, kind: &str) -> String {
        let dir = if self.asc { "ASC" } else { "DESC" };
        let key = match self.by {
            SortBy::Created => return format!(" ORDER BY number {dir}"),
            SortBy::Updated => "updated_at".to_string(),
            SortBy::Comments => format!(
                "(SELECT COUNT(*) FROM comments WHERE comments.subject_kind = '{kind}' AND comments.subject_id = {table}.id AND comments.tracking = 0 AND comments.deleted_at IS NULL)"
            ),
        };
        format!(" ORDER BY {key} {dir}, number {dir}")
    }
}

/// What a repo's change list narrows to (`GET …/changes`); unset fields don't narrow.
#[derive(Default)]
pub struct ChangeFilter<'a> {
    /// Any of these (none: every state).
    pub states: &'a [ChangeState],
    /// Numbered below it: the next page.
    pub before: Option<i64>,
    /// The title holds it, any case.
    pub q: Option<&'a str>,
    /// By this author (roll's, or the account on its host), any case.
    pub author: Option<&'a str>,
    /// With this label, any case.
    pub label: Option<&'a str>,
    /// Waiting on this reviewer (kind, name) at its head.
    pub review_requested: Option<(&'a str, &'a str)>,
    /// Assigned to this person (a name), any case.
    pub assignee: Option<&'a str>,
    /// Assigned to nobody.
    pub unassigned: bool,
    /// In this milestone (or none, or any).
    pub milestone: Option<crate::milestones::Narrow>,
    pub draft: Option<bool>,
    /// In this order (none: newest first).
    pub sort: Option<ListSort>,
    /// Rows skipped (a sorted list's next page).
    pub offset: usize,
}

const CHANGE_COLS: &str = "id, repo_id, number, title, body, author, state, base, head, revision, work_item, branch, github_pr, \
                           github_url, preview, landed_as, conflict, created_at, updated_at, trusted, draft, \
                           (run_approved_head IS NOT NULL AND run_approved_head = head), labels, preview_hold, github_author, host, host_author, ended_at, \
                           (SELECT name FROM owners WHERE owners.id = changes.ended_by), auto_land_by, \
                           (SELECT name FROM owners WHERE owners.id = changes.auto_land_by), base_branch, land_method, assignee, \
                           (SELECT number FROM milestones WHERE milestones.id = changes.milestone) AS milestone_number, (SELECT title FROM milestones WHERE milestones.id = changes.milestone) AS milestone_title, changes.bot_id";

fn change_row(r: &Row<'_>) -> code_sql::Result<Change> {
    Ok(Change {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        repo: String::new(),
        number: r.get::<_, i64>(2)? as u64,
        title: r.get(3)?,
        body: r.get(4)?,
        author: r.get(5)?,
        state: ChangeState::parse(&r.get::<_, String>(6)?).unwrap_or(ChangeState::Open),
        base: r.get(7)?,
        head: r.get(8)?,
        revision: r.get::<_, i64>(9)? as u64,
        work_item: r.get(10)?,
        branch: r.get(11)?,
        base_branch: r.get(31)?,
        github_pr: r.get::<_, Option<i64>>(12)?.map(|n| n as u64),
        github_url: link(r.get(13)?),
        origin: match (r.get::<_, Option<String>>(25)?.as_deref().and_then(code_forge::HostKind::parse), r.get::<_, Option<i64>>(12)?) {
            (Some(host), Some(n)) => Some(crate::model::Origin { host, number: n as u64, url: link(r.get(13)?), author: r.get(26)? }),
            _ => None,
        },
        checks: Vec::new(),
        preview: r.get::<_, Option<String>>(14)?.and_then(|s| serde_json::from_str(&s).ok()),
        preview_teardown: None,
        landed_as: r.get(15)?,
        conflict: r.get::<_, Option<String>>(16)?.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
        trusted: r.get::<_, i64>(19)? != 0,
        draft: r.get::<_, i64>(20)? != 0,
        run_approved: r.get::<_, i64>(21)? != 0,
        outside: r.get::<_, i64>(19)? == 0,
        labels: serde_json::from_str(&r.get::<_, String>(22)?).unwrap_or_default(),
        preview_hold: r.get::<_, Option<String>>(23)?.and_then(|s| serde_json::from_str(&s).ok()),
        github_author: r.get(24)?,
        ended_at: r.get(27)?,
        ended_by: r.get(28)?,
        auto_land_by: r.get(29)?,
        land_method: r.get(32)?,
        assignee_id: r.get(33)?,
        assignee: None,
        milestone: crate::milestones::of_row(r.get(34)?, r.get(35)?),
        auto_land: r.get::<_, Option<String>>(30)?.map(|by| crate::model::AutoLand { by }),
        bot: None,
        bot_id: r.get(36)?,
        queue: None,
        blockers: Vec::new(),
        notices: Vec::new(),
        review: None,
    })
}

/// The change's preview `old` (stored JSON) just went: keep what its environment said in the
/// change's `preview_hold`, for its project's `required` previews rules ([`PreviewHold::after`]).
fn hold_gone_in(c: &Conn<'_>, id: &str, old: Option<&str>) -> code_sql::Result<()> {
    let Some(env) = old.and_then(|o| serde_json::from_str::<Preview>(o).ok()).and_then(|p| p.environment) else { return Ok(()) };
    // What the projects' filters left out stays.
    let left_out = held_in(c, id)?.unwrap_or_default().left_out;
    c.execute("UPDATE changes SET preview_hold = ? WHERE id = ?", params![json(&PreviewHold { left_out, ..PreviewHold::after(&env) }), id])?;
    Ok(())
}

/// The change's `preview_hold` (`None`: no such change).
fn held_in(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<PreviewHold>> {
    let kept: Option<Option<String>> = c.query_row("SELECT preview_hold FROM changes WHERE id = ?", [id], |r| r.get(0)).optional()?;
    Ok(kept.map(|h| h.and_then(|h| serde_json::from_str(&h).ok()).unwrap_or_default()))
}

/// A queue entry as stored.
#[derive(Clone, Debug)]
pub struct EntryRow {
    pub id: String,
    pub change_id: String,
    pub repo_id: String,
    pub seq: i64,
    pub lane: Lane,
    pub state: EntryState,
    pub error: Option<String>,
    pub batch_id: Option<String>,
    pub landed_as: Option<String>,
    pub enqueued_by: Option<String>,
    pub enqueued_at: i64,
    pub finished_at: Option<i64>,
    /// The log tail behind `error` (failing checks' output), when there is one.
    pub output: Option<String>,
}

const ENTRY_COLS: &str =
    "id, change_id, repo_id, seq, lane, state, error, batch_id, landed_as, enqueued_by, enqueued_at, finished_at, output";

fn entry_row(r: &Row<'_>) -> code_sql::Result<EntryRow> {
    Ok(EntryRow {
        id: r.get(0)?,
        change_id: r.get(1)?,
        repo_id: r.get(2)?,
        seq: r.get(3)?,
        lane: Lane::parse(&r.get::<_, String>(4)?).unwrap_or(Lane::Normal),
        state: EntryState::parse(&r.get::<_, String>(5)?).unwrap_or(EntryState::Waiting),
        error: r.get(6)?,
        batch_id: r.get(7)?,
        landed_as: r.get(8)?,
        enqueued_by: r.get(9)?,
        enqueued_at: r.get(10)?,
        finished_at: r.get(11)?,
        output: r.get(12)?,
    })
}

/// Active entries in queue order: the batch being tested, then the waiting ones; urgent before
/// normal within each (the order a batch is built in), FIFO within a lane.
const QUEUE_RANK: &str = "(CASE WHEN state = 'waiting' THEN 2 ELSE 0 END + CASE lane WHEN 'urgent' THEN 0 ELSE 1 END)";
const QUEUE_ORDER: &str = "(CASE WHEN state = 'waiting' THEN 2 ELSE 0 END + CASE lane WHEN 'urgent' THEN 0 ELSE 1 END), seq";

#[derive(Clone, Debug, Default)]
pub struct RepoQueue {
    pub paused: bool,
    pub batch_size: Option<usize>,
    pub last_green: Option<String>,
}

const WORK_COLS: &str =
    "id, repo_id, number, title, body, labels, priority, state, source, github_url, claimed_by, lease_until, created_at, updated_at, outside, assignee, delegate, parent_id, acceptance, opened_by, duplicate_of, \
     (SELECT number FROM milestones WHERE milestones.id = work_items.milestone) AS milestone_number, (SELECT title FROM milestones WHERE milestones.id = work_items.milestone) AS milestone_title";

fn work_row(r: &Row<'_>) -> code_sql::Result<WorkItem> {
    Ok(WorkItem {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        repo: String::new(),
        number: r.get::<_, i64>(2)? as u64,
        title: r.get(3)?,
        body: r.get(4)?,
        labels: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        priority: r.get(6)?,
        state: WorkState::parse(&r.get::<_, String>(7)?).unwrap_or(WorkState::Open),
        source: r.get(8)?,
        github_url: link(r.get(9)?),
        origin: crate::model::Origin::of_source(&r.get::<_, String>(8)?, link(r.get(9)?)),
        claimed_by: r.get(10)?,
        lease_until: r.get(11)?,
        changes: Vec::new(),
        linked: Vec::new(),
        parent_id: r.get(17)?,
        acceptance: serde_json::from_str(&r.get::<_, String>(18)?).unwrap_or_else(|_| serde_json::json!([])),
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        outside: r.get::<_, i64>(14)? != 0,
        assignee: None,
        delegate: None,
        author: None,
        opened_by: r.get(19)?,
        duplicate_of: r.get(20)?,
        milestone: crate::milestones::of_row(r.get(21)?, r.get(22)?),
        blocked: 0,
        assignee_id: r.get(15)?,
        delegate_id: r.get(16)?,
    })
}

fn json(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// An address an outside host gave, read as none unless it's a [`crate::model::web_link`].
pub(crate) fn link(u: Option<String>) -> Option<String> {
    u.filter(|u| crate::model::web_link(u))
}

/// A `checks` row: `name, status, source, url, summary, started_at, finished_at, decision, diagnosis`.
fn check_row(r: &Row<'_>) -> code_sql::Result<Check> {
    Ok(Check {
        name: r.get(0)?,
        status: CheckStatus::parse(&r.get::<_, String>(1)?).unwrap_or(CheckStatus::Queued),
        source: r.get(2)?,
        // Reported before links were checked: shown without one.
        url: r.get::<_, Option<String>>(3)?.filter(|u| crate::model::web_link(u)),
        summary: r.get(4)?,
        started_at: r.get(5)?,
        finished_at: r.get(6)?,
        decision: r.get::<_, Option<String>>(7)?.and_then(|d| serde_json::from_str(&d).ok()),
        diagnosis: r.get::<_, Option<String>>(8)?.and_then(|d| serde_json::from_str(&d).ok()),
    })
}

/// A row limit as a parameter. `usize::MAX` (no limit) must stay positive: SQLite reads a
/// negative LIMIT as none, Postgres refuses it.
pub(crate) fn limit(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Fields of a new work item.
pub struct NewWork<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub labels: &'a [String],
    pub priority: i64,
    pub source: &'a str,
    pub github_url: Option<&'a str>,
    pub state: WorkState,
    /// Opened by someone who can't push (see [`WorkItem::outside`]).
    pub outside: bool,
}

/// Fields of a new change.
pub struct NewChange<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub author: &'a str,
    pub base: &'a str,
    pub head: &'a str,
    pub work_item: Option<&'a str>,
    pub branch: Option<&'a str>,
    /// The branch its host's merge request is into, when that isn't the default branch.
    pub base_branch: Option<&'a str>,
    pub trusted: bool,
    pub draft: bool,
    /// The person who opened it (a user owner's id), told of how it ends (the inbox); none when a
    /// push or a token without a person made it (a push sets it after, `set_opened_by`).
    pub opened_by: Option<&'a str>,
    /// Who the repo's watchers hear opened it when no person did: a bot (its id, as its comments
    /// name it). Never the opener's own outcome: that's `opened_by`'s.
    pub announced_by: Option<&'a str>,
}

/// [`Db::add_change_events`] inside a write that's already open (the events go with what they say).
pub(crate) fn change_events_in(c: &code_sql::Conn<'_>, change_id: &str, events: &[(&str, Value)], by: Option<&str>) -> code_sql::Result<()> {
    let last: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_events WHERE change_id = ?", [change_id], |r| r.get(0))?;
    let t = now();
    for (k, (kind, data)) in events.iter().enumerate() {
        c.execute(
            "INSERT INTO change_events (change_id, seq, kind, at, by_id, data) VALUES (?, ?, ?, ?, ?, ?)",
            params![change_id, last + 1 + k as i64, kind, t, by, data.to_string()],
        )?;
    }
    Ok(())
}

/// Columns added after their table first shipped: `(table, column, declaration)`. Added on open
/// when missing; idempotent, so several nodes may start at once.
const COLUMNS: &[(&str, &str, &str)] = &[
    // Gateway keys from before a person's own keys (docs/code/gateway.md, "Your model access").
    ("agent_gateway_keys", "created_by", "TEXT"),
    // Gateway keys from before a person's gateway could be used in an org they run.
    ("agent_gateway_keys", "org_id", "TEXT"),
    ("bot_gateway_clients", "gateway_id", "TEXT"),
    // CI records from before a log said why it stops short, and a run why it was free as a kind.
    ("ci_runs", "log_short_why", "TEXT"),
    ("ci_runs", "free_kind", "TEXT"),
    ("ci_usage", "free_no_rates", "INTEGER NOT NULL DEFAULT 0"),
    ("ci_usage", "free_roll", "INTEGER NOT NULL DEFAULT 0"),
    ("ci_usage", "free_probe", "INTEGER NOT NULL DEFAULT 0"),
    ("ci_usage", "free_unrunnable", "INTEGER NOT NULL DEFAULT 0"),
    ("ci_usage", "free_stopped", "INTEGER NOT NULL DEFAULT 0"),
    ("ci_usage", "free_own_runner", "INTEGER NOT NULL DEFAULT 0"),
    // CI records from before a pass could stand by the files it used.
    ("ci_usage", "free_audit", "INTEGER NOT NULL DEFAULT 0"),
    // Items opened before a second break was told from the first.
    ("broken_main_at", "checks", "TEXT NOT NULL DEFAULT ''"),
    ("ci_counters", "audited", "INTEGER NOT NULL DEFAULT 0"),
    ("ci_counters", "audit_wrong", "INTEGER NOT NULL DEFAULT 0"),
    // Databases from before roll's reviewer recorded how a review was made.
    ("reviews", "ai", "TEXT"),
    // Databases from before `changes.trusted`.
    ("changes", "trusted", "INTEGER NOT NULL DEFAULT 1"),
    // Databases from before drafts and approved runs.
    ("changes", "draft", "INTEGER NOT NULL DEFAULT 0"),
    ("changes", "run_approved_head", "TEXT"),
    // Who opened a change, for the inbox's outcomes (#2469's next).
    ("changes", "opened_by", "TEXT"),
    // The bot that opened a change (docs/code/bots.md §4.7: `Change.bot`).
    ("changes", "bot_id", "TEXT"),
    // Who opened an issue (its author), and the issue it was closed as a duplicate of (its number).
    ("work_items", "opened_by", "TEXT"),
    ("work_items", "duplicate_of", "INTEGER"),
    // A draft release's target: where its tag is made when it's published (#2533's review).
    ("releases", "target", "TEXT"),
    // A release file's state: 'uploading', 'ready' or 'deleting' (the orphan-safe order).
    ("release_assets", "state", "TEXT NOT NULL DEFAULT 'ready'"),
    ("release_assets", "sha256", "TEXT"),
    ("release_assets", "part_size", "INTEGER"),
    ("release_assets", "replaces", "TEXT"),
    ("release_assets", "takes_name", "TEXT"),
    ("release_assets", "upload_key", "TEXT"),
    // Databases from before changes had labels (a GitHub pull request's, or set in roll).
    ("changes", "labels", "TEXT NOT NULL DEFAULT '[]'"),
    // Databases from before a previews rule held a change without a preview.
    ("changes", "preview_hold", "TEXT"),
    // Databases from before a change kept the login GitHub says opened its pull request.
    ("changes", "github_author", "TEXT"),
    // Host connections from before roll kept the account their token acts as.
    ("host_connections", "account", "TEXT"),
    ("host_connections", "account_note", "TEXT"),
    ("host_connections", "account_id", "TEXT"),
    ("host_connections", "product", "TEXT"),
    ("host_connections", "learned_at", "INTEGER"),
    // Databases from before a project's previews rules held a repo's changes from their first head.
    ("repos", "preview_rules", "TEXT"),
    // Databases from before queue entries kept a failure's output apart from its reason.
    ("queue_entries", "output", "TEXT"),
    // Databases from before AI jobs reported their stage.
    ("ai_jobs", "stage", "TEXT"),
    ("ai_jobs", "progress", "TEXT"),
    // Which node runs a job and until when its claim holds (renewed while it runs), so a
    // restarting node re-queues only jobs nobody is running any more.
    ("ai_jobs", "claimed_by", "TEXT"),
    ("ai_jobs", "lease_until", "INTEGER"),
    // Databases from before webhooks remembered where in the land log they started.
    ("repo_webhooks", "since_seq", "INTEGER NOT NULL DEFAULT 0"),
    // Databases from before deliveries kept the start of the response.
    ("review_deliveries", "last_response", "TEXT"),
    // Databases from before tokens could be listed and revoked.
    ("owner_tokens", "id", "TEXT"),
    ("owner_tokens", "prefix", "TEXT"),
    ("owner_tokens", "last_used_at", "INTEGER"),
    // Databases from before device logins said which machine asks.
    // A bot's private chat and the agents it starts (docs/code/bots.md, "Agents a bot starts"):
    // the person who alone sees the record.
    ("agent_entities", "private_to", "TEXT"),
    // When a step's long output is cut here (`agents::store::cut_old_output`). NULL: nothing to
    // cut. 0, as every row from before: not looked at yet.
    ("agent_entities", "cut_at", "INTEGER DEFAULT 0"),
    ("agent_logins", "hostname", "TEXT"),
    ("agent_logins", "os", "TEXT"),
    // Agents databases from before sandboxes.
    ("agent_machines", "sandbox", "TEXT"),
    // Agents databases from before work item claims were kept alive.
    ("agent_links", "claimant", "TEXT"),
    // Agents databases from before grants named the one ref they push.
    ("agent_grants", "push_ref", "TEXT"),
    // Agents databases from before a machine worked on another owner's repos: whose rights such a
    // grant stands on (docs/code/agents.md, "Agents in roll code").
    ("agent_grants", "via", "TEXT"),
    // Agents databases from before logins were capped per client.
    ("agent_logins", "client", "TEXT"),
    ("agent_logins", "machine_id", "TEXT"),
    // Agents databases from before the mirror's quota.
    ("agent_machines", "records", "INTEGER NOT NULL DEFAULT 0"),
    ("agent_machines", "size", "INTEGER NOT NULL DEFAULT 0"),
    // Agents databases from before machines had a colour and a kind.
    ("agent_machines", "appearance", "TEXT"),
    // Agents databases from before temporary machines (docs/code/agents.md, "Roles"): the
    // lifetime (MachineLifetime JSON), when it was last used, the end its owner was warned of,
    // why it waits past it, and when its expiry was claimed.
    ("agent_machines", "lifetime", "TEXT"),
    ("agent_machines", "used_at", "INTEGER"),
    ("agent_machines", "expiry_warned", "INTEGER"),
    ("agent_machines", "expiry_waiting", "TEXT"),
    ("agent_machines", "expired_at", "INTEGER"),
    // Sandboxes from before they slept when idle.
    ("agent_sandboxes", "last_active_at", "INTEGER"),
    // Sandboxes from before they recorded who copied a secrets environment into them.
    ("agent_sandboxes", "secrets_by", "TEXT"),
    // What a bot's turn named the sandbox it asked for (`bots::turn::home`), never shown: a retry
    // after a crash finds the one it made by it.
    ("agent_sandboxes", "nonce", "TEXT"),
    // Sandboxes from before they kept where copied secrets came from, and whether they went.
    ("agent_sandboxes", "secrets_from", "TEXT"),
    ("agent_sandboxes", "secrets_dropped", "TEXT"),
    // Sandboxes from before they named the copied variables they started without.
    ("agent_sandboxes", "secrets_unset", "TEXT"),
    // Sandboxes from before prices followed the provider: their rates as of the last look, and
    // each month's time stopped and amounts charged (`agent_sandboxes_marked_up` fills them in).
    ("agent_sandboxes", "running_cost_nanos", "INTEGER"),
    ("agent_sandboxes", "stopped_cost_nanos", "INTEGER"),
    ("agent_sandboxes", "markup_percent", "INTEGER"),
    // Sandboxes from before sizes had a tier (all of them `shared`).
    ("agent_sandboxes", "tier", "TEXT"),
    // Sandboxes from before roll's machines billed a namespace's account (the next look moves
    // their machines there), made for a project, and kept the plan limit that refused them.
    ("agent_sandboxes", "account", "TEXT"),
    ("agent_sandboxes", "project", "TEXT"),
    ("agent_sandboxes", "plan_limit", "TEXT"),
    ("agent_sandboxes", "image", "TEXT"),
    ("agent_sandboxes", "image_target", "TEXT"),
    ("agent_sandboxes", "env_scrub", "INTEGER NOT NULL DEFAULT 0"),
    ("agent_sandboxes", "copy_of", "TEXT"),
    ("agent_sandboxes", "disk_max_gb", "INTEGER"),
    ("agent_sandboxes", "public_ports", "TEXT"),
    ("agent_sandboxes", "idle_minutes", "INTEGER"),
    ("agent_sandboxes", "being_made_until", "INTEGER"),
    ("agent_sandbox_usage", "stopped_ms", "INTEGER NOT NULL DEFAULT 0"),
    ("agent_sandbox_usage", "cost_nanos", "INTEGER"),
    ("agent_sandbox_usage", "price_nanos", "INTEGER NOT NULL DEFAULT 0"),
    // Automation runs from before a wake during a step's attempt was kept.
    ("automation_runs", "woken", "INTEGER NOT NULL DEFAULT 0"),
    // Work items from before issues said whether their author can push (the next sync says).
    ("work_items", "outside", "INTEGER NOT NULL DEFAULT 0"),
    // Reviews and comments from before they said whether their author can push.
    ("reviews", "outside", "INTEGER NOT NULL DEFAULT 0"),
    ("review_comments", "outside", "INTEGER NOT NULL DEFAULT 0"),
    // Signing secrets and URLs from before they were sealed (`crate::kept::seal_at_rest` seals them).
    ("repo_webhooks", "secret_sealed", "INTEGER NOT NULL DEFAULT 0"),
    ("review_apps", "secret_sealed", "INTEGER NOT NULL DEFAULT 0"),
    ("repo_webhooks", "url_sealed", "INTEGER NOT NULL DEFAULT 0"),
    ("review_apps", "url_sealed", "INTEGER NOT NULL DEFAULT 0"),
    // Databases from before roll CI said what it decided for a check.
    ("checks", "decision", "TEXT"),
    ("checks", "diagnosis", "TEXT"),
    // Databases from before an owner's provider key could be a roll secrets reference.
    ("owner_review_providers", "key_ref", "TEXT"),
    ("owner_review_providers", "key_maker", "TEXT"),
    // Databases from before repos connected to hosts other than GitHub's App (`hosts::Remote`).
    ("repos", "remote", "TEXT"),
    // Databases from before a change said which host its merge request is on.
    ("changes", "host", "TEXT"),
    // Databases from before roll CI's runs were records: a kept pass names its run.
    ("ci_results", "run", "INTEGER"),
    // Databases from before runs could go to an owner's own runner: the record names it.
    ("ci_runs", "runner", "TEXT"),
    ("ci_runs", "runner_name", "TEXT"),
    ("ci_runners", "link_id", "TEXT"),
    // From before a runner's environments were bound to who let it receive them: such a row's
    // environments go nowhere until a manager who may reveal them enables it again.
    ("ci_runner_repos", "secrets_by", "TEXT"),
    // Host connections from before roll noticed a refused token and a token could be replaced.
    ("host_connections", "refused_at", "INTEGER"),
    ("host_connections", "replaced_at", "INTEGER"),
    // Databases from before profiles: whether an owner shows its agents' usage on its page, and
    // whose profile a queued change's landing counts on (`crate::profile::Credit`).
    ("owners", "show_usage", "INTEGER NOT NULL DEFAULT 0"),
    ("queue_entries", "credit", "TEXT"),
    // Databases from before a change kept how its host shows the account that opened it.
    ("changes", "host_author", "TEXT"),
    // When it landed or was closed (the timeline's last line): set once as it ends, cleared on reopen.
    ("changes", "ended_at", "INTEGER"),
    // Who ended it (the person who closed or landed it, an owner id; none for an agent, the queue
    // or the server): the timeline's "ada closed this".
    ("changes", "ended_by", "TEXT"),
    // Who pushed a revision (a `Credit` as stored): the timeline's "ada pushed revision 3".
    ("change_revisions", "pushed_by", "TEXT"),
    // Auto-land on (`auto_land.rs`): the person who turned it on (an owner id), whose landing it is.
    ("changes", "auto_land_by", "TEXT"),
    // The branch a host's merge request is into when it isn't the default branch (NULL: the
    // default branch, as every change from before roll kept these is).
    ("changes", "base_branch", "TEXT"),
    // How landing a change lands it (`squash`; none: its commits, rebased).
    ("changes", "land_method", "TEXT"),
    // The person who answers for a change (an owner id; GitHub's assignee).
    ("changes", "assignee", "TEXT"),
    // How a repo's pull requests may land (a JSON list of `squash::METHODS`) and which by default;
    // none: both, rebasing.
    ("repos", "land_methods", "TEXT"),
    ("repos", "default_land_method", "TEXT"),
    // The default branch's head a change landed onto (a changeset id): a revert undoes what's
    // between it and `landed_as`. NULL for a change that landed before roll kept it.
    ("changes", "landed_onto", "TEXT"),
    // A comment's picture something links (`attachments.rs`); those kept before it was counted are.
    ("attachments", "linked", "INTEGER NOT NULL DEFAULT 1"),
    // Uploaded by someone who didn't write the repo then: theirs share a small part of it.
    ("attachments", "outside", "INTEGER NOT NULL DEFAULT 0"),
    // When the sweep last found a picture's link (unix ms), and when it found it gone: an unlinked
    // picture waits from then, not from its upload.
    ("attachments", "checked_ms", "INTEGER"),
    ("attachments", "unlinked_ms", "INTEGER"),
    // The milestone a change or an issue is in (a `milestones` row's id; `milestones.rs`).
    ("changes", "milestone", "TEXT"),
    ("work_items", "milestone", "TEXT"),
    // Who wrote the words a change closes an issue by (a person's owner id).
    ("change_closes", "by_id", "TEXT"),
];

/// An owner token as a request resolves it.
#[derive(Clone, Debug)]
pub struct TokenRow {
    /// The token's id (`tok_…`), as the dashboard's tokens list shows it.
    pub id: Option<String>,
    pub owner_id: String,
    pub name: String,
    /// A bot's token (`agent:<handle>`): the bot.
    pub bot_id: Option<String>,
    /// A turn's token: the turn it was minted for.
    pub turn_id: Option<String>,
    /// When it stops working (a turn's token), Unix seconds.
    pub expires_at: Option<i64>,
}

impl Db {
    /// Open control.db in `sql`: create what's missing and bring old databases up to date.
    /// Every node of a cluster may do this at once.
    pub fn open(sql: code_sql::Db) -> Result<Db> {
        for schema in [
            SCHEMA,
            crate::review::store::SCHEMA,
            crate::ai::store::SCHEMA,
            crate::webhooks::SCHEMA,
            crate::leaks::SCHEMA,
            crate::reseal::SCHEMA,
            crate::github::SCHEMA,
            crate::hosts::SCHEMA,
            crate::broken::SCHEMA,
            crate::ci::SCHEMA,
            crate::ci::look::SCHEMA,
            crate::ci::runs::SCHEMA,
            crate::ci::proof::SCHEMA,
            crate::ci_runners::SCHEMA,
            crate::ci_runners::hosted::store::SCHEMA,
            crate::ci_runners::actions::store::SCHEMA,
            crate::ci_runners::share::SCHEMA,
            crate::mcp::SCHEMA,
            crate::mcp_flow::SCHEMA,
            crate::agents::SCHEMA,
            crate::agents::share::SCHEMA,
            crate::agents::sandbox::store::SCHEMA,
            crate::agents::sandbox::ports::SCHEMA,
            crate::agents::docs::SCHEMA,
            crate::agents::endpoints::SCHEMA,
            crate::agents::endpoint_refs::SCHEMA,
            crate::agents::gateway::SCHEMA,
            crate::agents::gateway_links::SCHEMA,
            crate::agents::gateway_share::SCHEMA,
            crate::agents::gateway_people::SCHEMA,
            crate::agents::automations::SCHEMA,
            crate::agents::linear::SCHEMA,
            crate::trackers::SCHEMA,
            crate::profile::SCHEMA,
            crate::stars::SCHEMA,
            crate::feed::SCHEMA,
            crate::reads::SCHEMA,
            crate::inbox::SCHEMA,
            crate::reactions::SCHEMA,
            crate::viewed::SCHEMA,
            crate::attachments::SCHEMA,
            crate::mail::SCHEMA,
            crate::closes::SCHEMA,
            crate::squash::SCHEMA,
            crate::releases::SCHEMA,
            crate::milestones::SCHEMA,
            crate::collaborators::SCHEMA,
            crate::saved_replies::SCHEMA,
            crate::bots::SCHEMA,
            crate::bots::pool::SCHEMA,
            crate::bots::gateway::SCHEMA,
            crate::bots::goals::SCHEMA,
            crate::bots::exchanges::SCHEMA,
            crate::bots::manage::SCHEMA,
            crate::bots::platform::SCHEMA,
            crate::bots::profile::SCHEMA,
        ] {
            sql.ensure_schema(schema)?;
        }
        for (table, column, decl) in COLUMNS.iter().chain(crate::bots::COLUMNS).chain(crate::bots::platform::COLUMNS) {
            sql.add_column(table, column, decl)?;
        }
        // A goal's children are read by their parent (bots.md §5.7); the column is newer than
        // the table.
        sql.migrate("work_items_parent_index", |c| c.execute_batch("CREATE INDEX IF NOT EXISTS work_parent ON work_items (parent_id)"))?;
        // A changeset's page names the change it landed from (`landed_as`, newer than the table's
        // indexes), or a pull request a host merged by its head.
        sql.migrate("changes_landed_as_index", |c| c.execute_batch("CREATE INDEX IF NOT EXISTS changes_landed_as ON changes (repo_id, landed_as)"))?;
        sql.migrate("changes_head_index", |c| c.execute_batch("CREATE INDEX IF NOT EXISTS changes_head ON changes (repo_id, head)"))?;
        // A milestone's counts and lists (`milestones.rs`); the columns are newer than the tables.
        sql.migrate("milestone_indexes", |c| {
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS changes_milestone ON changes (repo_id, milestone) WHERE milestone IS NOT NULL; \
                 CREATE INDEX IF NOT EXISTS work_milestone ON work_items (repo_id, milestone) WHERE milestone IS NOT NULL",
            )
        })?;
        sql.migrate("agent_entities_cut_index", |c| {
            c.execute_batch("CREATE INDEX IF NOT EXISTS agent_entities_cut ON agent_entities (cut_at) WHERE kind = 'node' AND cut_at IS NOT NULL")
        })?;
        sql.migrate("feed_indexes", |c| c.execute_batch(crate::feed::INDEXES))?;
        // The picture sweep looks for links in a repo's own text (`attachments.rs`).
        sql.migrate("comments_repo_indexes", |c| {
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS comments_repo ON comments (repo_id); \
                 CREATE INDEX IF NOT EXISTS review_comments_repo ON review_comments (repo_id); \
                 CREATE INDEX IF NOT EXISTS reviews_repo ON reviews (repo_id)",
            )
        })?;
        // A person's own pull requests and issues across repos (`mine.rs`); both columns are newer
        // than their tables.
        sql.migrate("your_work_indexes", |c| {
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS changes_opened_by ON changes (opened_by, updated_at); \
                 CREATE INDEX IF NOT EXISTS work_assignee ON work_items (assignee, updated_at)",
            )
        })?;
        // A token named `agent:<x>` is a bot's (docs/code/bots.md §4.1): ones from before bots
        // name no bot record and go (roll isn't public: no compatibility path).
        // A person has one chat with a bot (docs/code/bots.md §2.1): their earlier chat sessions
        // (and test chats) fold into the newest, oldest turns first.
        sql.migrate("bot_chats_one_per_person", crate::bots::sessions::fold_chats)?;
        // A carry-on (bots.md §5.8, 2) was written as `chat` before it had its own origin, so it
        // read as the person's words: its key (`carry_on:<turn>`) is only ever a carry-on's.
        sql.migrate("bot_carry_on_origin", |c| {
            c.execute("UPDATE bot_turns SET origin = 'carry_on' WHERE substr(key, 1, 9) = 'carry_on:' AND origin <> 'carry_on'", ())?;
            Ok(())
        })?;
        // A turn's memory is its repo's, and fenced until an admin confirms it (bots.md §7.8):
        // what turns wrote before that is untrusted.
        sql.migrate("bot_memory_turns_fenced", crate::bots::memory::fence_old_turns)?;
        // A bot works without a grant (bots.md §4.1): bots nobody narrowed take Full access.
        sql.migrate("bots_full_access_by_default", crate::bots::access::full_by_default)?;
        // Which turns may still run threads in full_access (`bots::lower::active`), asked per request.
        sql.migrate("bot_turns_full_on_index", |c| {
            c.execute("CREATE INDEX IF NOT EXISTS bot_turns_full_on ON bot_turns (full_on)", ())?;
            Ok(())
        })?;
        sql.migrate("agent_tokens_need_a_bot", |c| {
            c.execute("DELETE FROM owner_tokens WHERE name LIKE 'agent:%' AND bot_id IS NULL", ())?;
            Ok(())
        })?;
        // Sandbox prices were per month (`monthly_cents`) before they were per running hour: the
        // column takes its new name and a price a month becomes one an hour (730 h, rounded up).
        // Every sandbox query read `hourly_cents`, so an old database answered 500 everywhere.
        sql.migrate("agent_sandboxes_hourly_cents", |c| {
            for table in ["agent_sandboxes", "agent_sandbox_usage"] {
                if c.has_column(table, "monthly_cents")? && !c.has_column(table, "hourly_cents")? {
                    c.execute_batch(&format!("ALTER TABLE {table} RENAME COLUMN monthly_cents TO hourly_cents"))?;
                    c.execute(&format!("UPDATE {table} SET hourly_cents = (hourly_cents + 729) / 730"), ())?;
                }
            }
            Ok(())
        })?;
        // Sandboxes whose kept env names something that makes programs load code (copied from roll
        // secrets before roll refused them) take it out at their next start (`env_scrub`); only
        // those, as that start drops a sleeping machine's memory checkpoint.
        sql.migrate("agent_sandboxes_env_scrub", |c| {
            let rows = c.query("SELECT id, secrets_from FROM agent_sandboxes WHERE secrets_from IS NOT NULL AND deleted_at IS NULL", (), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for (id, from) in rows {
                let keys: Vec<String> = serde_json::from_str::<serde_json::Value>(&from).ok().and_then(|v| serde_json::from_value(v["keys"].clone()).ok()).unwrap_or_default();
                if keys.iter().any(|k| agent_proto::sandbox_env_injects(k)) {
                    c.execute("UPDATE agent_sandboxes SET env_scrub = 1 WHERE id = ?", [id.as_str()])?;
                }
            }
            Ok(())
        })?;
        // Sandboxes cost what their provider charges plus roll's markup, charged look by look, where
        // they had roll's own price per running hour (`hourly_cents`). What was charged stays as it
        // was: a month's running time at its old price becomes the amount charged (nano-dollars;
        // what the provider charged for it isn't known, so `cost_nanos` stays NULL), and the old
        // column goes (sandboxes take the new rates at their next look).
        sql.migrate("agent_sandboxes_marked_up", |c| {
            if c.has_column("agent_sandbox_usage", "hourly_cents")? {
                // ms × ¢/h × 10⁷ nano-dollars/¢ ÷ 3.6×10⁶ ms/h = ms × ¢/h × 25 / 9, rounded.
                c.execute("UPDATE agent_sandbox_usage SET price_nanos = (running_ms * hourly_cents * 25 + 4) / 9, cost_nanos = NULL", ())?;
            }
            for table in ["agent_sandboxes", "agent_sandbox_usage"] {
                if c.has_column(table, "hourly_cents")? {
                    c.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN hourly_cents"))?;
                }
            }
            Ok(())
        })?;
        // Old tokens get an id (idempotent: only rows without one), then ids are unique.
        sql.execute("UPDATE owner_tokens SET id = 'tok_' || substr(hash, 1, 14) WHERE id IS NULL", ())?;
        sql.ensure_schema("CREATE UNIQUE INDEX IF NOT EXISTS owner_tokens_id ON owner_tokens (id)")?;
        // Databases from before `outside_changesets`: every revision of an untrusted change is one.
        sql.migrate("outside_changesets_from_revisions", |c| {
            c.execute(
                "INSERT INTO outside_changesets (repo_id, changeset) SELECT c.repo_id, r.head FROM change_revisions r JOIN changes c ON c.id = r.change_id WHERE c.trusted = 0 ON CONFLICT (repo_id, changeset) DO NOTHING",
                (),
            )?;
            Ok(())
        })?;
        // Outside reports move to `check_reports`. `checks` keeps its key `(change_id, name)`, so a
        // node of the previous release still writes it during a rolling upgrade (its outside
        // reports land in `checks` as they always did; a new node reads both and prefers
        // `check_reports`; a later release moves what old nodes left there, once none is left).
        sql.migrate("check_reports_from_checks", |c| {
            c.execute(
                "INSERT INTO check_reports (change_id, revision, name, status, source, url, summary, started_at, finished_at, decision, diagnosis) \
                 SELECT k.change_id, c.revision, k.name, k.status, k.source, k.url, k.summary, k.started_at, k.finished_at, NULL, NULL \
                 FROM checks k JOIN changes c ON c.id = k.change_id WHERE k.source <> 'runner' \
                 ON CONFLICT (change_id, source, name) DO NOTHING",
                (),
            )?;
            c.execute("DELETE FROM checks WHERE source <> 'runner'", ())?;
            Ok(())
        })?;
        // Every merge request before `changes.host` was a GitHub pull request.
        sql.migrate("changes_host_github", |c| {
            c.execute("UPDATE changes SET host = 'github' WHERE github_pr IS NOT NULL AND host IS NULL", ())?;
            Ok(())
        })?;
        // `required_checks` was the queue's old name.
        sql.execute("UPDATE repos SET land_policy = 'queue' WHERE land_policy = 'required_checks'", ())?;
        Ok(Db { sql, ci: crate::ci::writes::writer() })
    }

    /// The database itself (tests, and statements of their own).
    pub fn sql(&self) -> &code_sql::Db {
        &self.sql
    }

    pub fn backend(&self) -> Backend {
        self.sql.backend()
    }

    /// One serializable transaction, durable when this returns. `f` may run more than once
    /// (Postgres conflicts), so it must only touch the database. (Reads go through
    /// [`code_sql::Db::query`] and friends: autocommit, each statement seeing the latest commit.)
    pub(crate) fn write<T>(&self, f: impl FnMut(&Conn<'_>) -> code_sql::Result<T>) -> Result<T> {
        Ok(self.sql.write(f)?)
    }

    // ── owners ──

    pub fn insert_owner(&self, o: &Owner) -> Result<bool> {
        self.write(|c| {
            let n = c.execute(
                "INSERT OR IGNORE INTO owners (id, name, kind, display_name, bio, url, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![o.id, o.name, o.kind.as_str(), o.display_name, o.bio, o.url, o.created_at],
            )?;
            if n == 1 {
                // The name is this owner's now, not a renamed one's old name.
                c.execute("DELETE FROM owner_redirects WHERE name_lower = ?", [o.name.as_str()])?;
            }
            Ok(n == 1)
        })
    }

    /// The owner an old name `name` leads to (an owner renamed away from it).
    pub fn owner_moved(&self, name: &str) -> Result<Option<Owner>> {
        Ok(self
            .sql
            .query_row(&format!("SELECT {OWNER_COLS} FROM owner_redirects d JOIN owners o ON o.id = d.owner_id WHERE d.name_lower = ?"), [name.to_ascii_lowercase()], owner_row)
            .optional()?)
    }

    /// Rename owner `id` to `name`, its old name leading to it: `false` when the name is taken.
    pub fn rename_owner(&self, id: &str, name: &str) -> Result<bool> {
        self.write(|c| {
            if c.query_row("SELECT 1 FROM owners WHERE name = ? AND id <> ?", [name, id], |_| Ok(())).optional()?.is_some() {
                return Ok(false);
            }
            let Some(old) = c.query_row("SELECT name FROM owners WHERE id = ?", [id], |r| r.get::<_, String>(0)).optional()? else { return Ok(false) };
            if old == name {
                return Ok(true);
            }
            c.execute("UPDATE owners SET name = ? WHERE id = ?", [name, id])?;
            c.execute("DELETE FROM owner_redirects WHERE name_lower = ?", [name])?;
            c.execute("INSERT INTO owner_redirects (name_lower, owner_id) VALUES (?, ?) ON CONFLICT (name_lower) DO UPDATE SET owner_id = excluded.owner_id", [old.as_str(), id])?;
            Ok(true)
        })
    }

    /// Names that no owner has lead to owner `id` (a redirect another owner already has stays).
    pub fn redirect_free_names(&self, id: &str, names: &[&str]) -> Result<()> {
        self.write(|c| {
            for n in names {
                if c.query_row("SELECT 1 FROM owners WHERE name = ?", [n], |_| Ok(())).optional()?.is_none() {
                    c.execute("INSERT INTO owner_redirects (name_lower, owner_id) VALUES (?, ?) ON CONFLICT (name_lower) DO NOTHING", [*n, id])?;
                }
            }
            Ok(())
        })
    }

    /// How many repos owner `id` holds.
    pub fn count_owner_repos(&self, id: &str) -> Result<u64> {
        Ok(self.sql.query_row("SELECT COUNT(*) FROM repos WHERE owner_id = ?", [id], |r| r.get::<_, i64>(0))? as u64)
    }

    /// Delete owner `id`, its tokens and redirects: `false` while it holds a repo.
    pub fn delete_owner(&self, id: &str) -> Result<bool> {
        self.write(|c| {
            if c.query_row("SELECT 1 FROM repos WHERE owner_id = ? LIMIT 1", [id], |_| Ok(())).optional()?.is_some() {
                return Ok(false);
            }
            for t in ["owner_tokens", "owner_redirects", "repo_redirects", "owner_pins", "contributions", "stars"] {
                c.execute(&format!("DELETE FROM {t} WHERE owner_id = ?"), [id])?;
            }
            c.execute("DELETE FROM follows WHERE follower = ?1 OR followee = ?1", [id])?;
            // A person's own profile goes with them (docs/code/bots.md §7.9).
            c.execute("DELETE FROM person_profile WHERE person = ?", [id])?;
            c.execute("DELETE FROM person_profile_settings WHERE person = ?", [id])?;
            crate::ci_runners::store::forget_owner(c, id)?;
            crate::collaborators::forget_person(c, id)?;
            crate::saved_replies::forget_person(c, id)?;
            crate::feed::forget(c, id)?;
            c.execute("DELETE FROM owners WHERE id = ?", [id])?;
            Ok(true)
        })
    }

    /// Move repo `r` to owner `to`, keeping its name; the old `owner/name` leads to it.
    pub fn transfer_repo(&self, r: &RepoRow, to: &str) -> Result<NameClaim> {
        let name_lower = r.name.to_ascii_lowercase();
        self.write(|c| {
            if c.query_row("SELECT 1 FROM repos WHERE owner_id = ? AND name_lower = ? AND id <> ?", params![to, name_lower, r.id], |_| Ok(())).optional()?.is_some() {
                return Ok(NameClaim::Taken);
            }
            if let Some(held) = held_by_old_name(c, to, &name_lower, &r.id)? {
                return Ok(NameClaim::Held(held));
            }
            c.execute("UPDATE repos SET owner_id = ?, updated_at = ? WHERE id = ?", params![to, now(), r.id])?;
            crate::collaborators::moved_to(c, &r.id, to)?;
            // The old owner's CI runners: nothing of theirs counts, is offered or shows here now.
            crate::ci_runners::store::forget_repo(c, &r.id)?;
            crate::ci_runners::hosted::store::forget_repo(c, &r.id)?;
            c.execute("DELETE FROM repo_redirects WHERE owner_id = ? AND name_lower = ?", params![to, name_lower])?;
            c.execute(
                "INSERT INTO repo_redirects (owner_id, name_lower, repo_id) VALUES (?, ?, ?) ON CONFLICT (owner_id, name_lower) DO UPDATE SET repo_id = excluded.repo_id",
                params![r.owner_id, name_lower, r.id],
            )?;
            Ok(NameClaim::Claimed)
        })
    }

    pub fn owner(&self, name: &str) -> Result<Option<Owner>> {
        Ok(self.sql.query_row(&format!("SELECT {OWNER_COLS} FROM owners o WHERE o.name = ?"), [name.to_ascii_lowercase()], owner_row).optional()?)
    }

    pub fn owner_by_id(&self, id: &str) -> Result<Option<Owner>> {
        Ok(self.sql.query_row(&format!("SELECT {OWNER_COLS} FROM owners o WHERE o.id = ?"), [id], owner_row).optional()?)
    }

    pub fn owners(&self) -> Result<Vec<Owner>> {
        Ok(self.sql.query(&format!("SELECT {OWNER_COLS} FROM owners o ORDER BY o.name"), (), owner_row)?)
    }

    pub fn update_owner(&self, id: &str, display_name: Option<&str>, bio: Option<&str>, url: Option<&str>, show_usage: Option<bool>) -> Result<()> {
        self.write(|c| {
            if let Some(v) = show_usage {
                c.execute("UPDATE owners SET show_usage = ? WHERE id = ?", params![v, id])?;
            }
            if let Some(v) = display_name {
                c.execute("UPDATE owners SET display_name = ? WHERE id = ?", params![v, id])?;
            }
            if let Some(v) = bio {
                c.execute("UPDATE owners SET bio = NULLIF(?, '') WHERE id = ?", params![v, id])?;
            }
            if let Some(v) = url {
                c.execute("UPDATE owners SET url = NULLIF(?, '') WHERE id = ?", params![v, id])?;
            }
            Ok(())
        })
    }

    /// A new owner token; `bot_id` for a bot's (`agent:<handle>`).
    pub fn insert_token(&self, hash: &str, id: &str, prefix: &str, owner_id: &str, name: &str, bot_id: Option<&str>) -> Result<()> {
        self.sql.execute(
            "INSERT INTO owner_tokens (hash, owner_id, name, created_at, id, prefix, bot_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![hash, owner_id, name, now(), id, prefix, bot_id],
        )?;
        Ok(())
    }

    /// A token's owner, name and (a bot's) bot and turn. Notes its use (at most once a minute per
    /// token), so a lookup only writes once a minute.
    pub fn token_owner(&self, hash: &str) -> Result<Option<TokenRow>> {
        let found: Option<(TokenRow, Option<i64>)> = self
            .sql
            .query_row("SELECT owner_id, name, last_used_at, bot_id, turn_id, expires_at, id FROM owner_tokens WHERE hash = ?", [hash], |r| {
                Ok((TokenRow { id: r.get(6)?, owner_id: r.get(0)?, name: r.get(1)?, bot_id: r.get(3)?, turn_id: r.get(4)?, expires_at: r.get(5)? }, r.get(2)?))
            })
            .optional()?;
        let Some((row, last_used)) = found else { return Ok(None) };
        let t = now();
        if last_used.is_none_or(|at| at < t - 60) {
            self.sql.execute(
                "UPDATE owner_tokens SET last_used_at = ? WHERE hash = ? AND (last_used_at IS NULL OR last_used_at < ?)",
                params![t, hash, t - 60],
            )?;
        }
        Ok(Some(row))
    }

    /// An owner's tokens (never the tokens themselves), newest first.
    pub fn tokens(&self, owner_id: &str) -> Result<Vec<Value>> {
        Ok(self.sql.query(
            "SELECT id, name, created_at, last_used_at, prefix FROM owner_tokens WHERE owner_id = ? ORDER BY created_at DESC, id",
            [owner_id],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "created_at": r.get::<_, i64>(2)?,
                    "last_used_at": r.get::<_, Option<i64>>(3)?,
                    "prefix": r.get::<_, Option<String>>(4)?,
                }))
            },
        )?)
    }

    /// Revoke an owner's token by id; whether there was one.
    pub fn delete_token(&self, owner_id: &str, id: &str) -> Result<bool> {
        Ok(self.sql.execute("DELETE FROM owner_tokens WHERE owner_id = ? AND id = ?", params![owner_id, id])? > 0)
    }

    // ── repos ──

    /// Insert a repo, unless the owner already has one by that name or it is a held old name.
    pub fn insert_repo(&self, r: &RepoRow) -> Result<NameClaim> {
        let (name_lower, required, github, remote, import) =
            (r.name.to_ascii_lowercase(), json(&r.required_checks), r.github.as_ref().map(json), r.remote.as_ref().map(json), r.import.as_ref().map(json));
        self.write(|c| {
            if let Some(held) = held_by_old_name(c, &r.owner_id, &name_lower, &r.id)? {
                return Ok(NameClaim::Held(held));
            }
            let n = c.execute(
                "INSERT OR IGNORE INTO repos (id, owner_id, name, name_lower, description, visibility, source, default_branch, \
                 land_policy, required_checks, github, remote, import, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    r.id,
                    r.owner_id,
                    r.name,
                    name_lower,
                    r.description,
                    r.visibility.as_str(),
                    r.source,
                    r.default_branch,
                    r.land_policy.as_str(),
                    required,
                    github,
                    remote,
                    import,
                    r.created_at,
                    r.updated_at
                ],
            )?;
            if n == 1 {
                // The name now belongs to this repo, not to whatever was renamed away from it.
                c.execute("DELETE FROM repo_redirects WHERE owner_id = ? AND name_lower = ?", params![r.owner_id, name_lower])?;
            }
            Ok(if n == 1 { NameClaim::Claimed } else { NameClaim::Taken })
        })
    }

    pub fn repo(&self, owner_id: &str, name: &str) -> Result<Option<RepoRow>> {
        Ok(self
            .sql
            .query_row(
                &format!("SELECT {REPO_COLS} FROM repos r JOIN owners o ON o.id = r.owner_id WHERE r.owner_id = ? AND r.name_lower = ?"),
                params![owner_id, name.to_ascii_lowercase()],
                repo_row,
            )
            .optional()?)
    }

    pub fn repo_by_id(&self, id: &str) -> Result<Option<RepoRow>> {
        Ok(self
            .sql
            .query_row(&format!("SELECT {REPO_COLS} FROM repos r JOIN owners o ON o.id = r.owner_id WHERE r.id = ?"), [id], repo_row)
            .optional()?)
    }

    /// The repos of `ids` that exist, read 200 to a query.
    pub fn repos_by_ids(&self, ids: &[String]) -> Result<Vec<RepoRow>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            out.extend(self.sql.query(&format!("SELECT {REPO_COLS} FROM repos r JOIN owners o ON o.id = r.owner_id WHERE r.id IN ({marks})"), chunk.to_vec(), repo_row)?);
        }
        Ok(out)
    }

    pub fn redirect(&self, owner_id: &str, name: &str) -> Result<Option<String>> {
        Ok(self
            .sql
            .query_row(
                "SELECT repo_id FROM repo_redirects WHERE owner_id = ? AND name_lower = ?",
                params![owner_id, name.to_ascii_lowercase()],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The names `repo_id` was renamed away from that still lead to it (`owner/name`, the name
    /// lowercase, as redirects keep it).
    pub fn old_names(&self, repo_id: &str) -> Result<Vec<String>> {
        Ok(self.sql.query(
            "SELECT o.name, d.name_lower FROM repo_redirects d JOIN owners o ON o.id = d.owner_id WHERE d.repo_id = ? ORDER BY d.name_lower",
            [repo_id],
            |r| Ok(format!("{}/{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?)
    }

    pub fn repos(&self, owner_id: Option<&str>) -> Result<Vec<RepoRow>> {
        self.repos_about(owner_id, None)
    }

    /// [`Db::repos`], only the ones filed under `topic` when one is given.
    pub fn repos_about(&self, owner_id: Option<&str>, topic: Option<&str>) -> Result<Vec<RepoRow>> {
        let sql = format!(
            "SELECT {REPO_COLS} FROM repos r JOIN owners o ON o.id = r.owner_id WHERE (CAST(?1 AS TEXT) IS NULL OR r.owner_id = ?1) \
             AND (CAST(?2 AS TEXT) IS NULL OR EXISTS (SELECT 1 FROM repo_topics t WHERE t.repo_id = r.id AND t.topic = ?2)) \
             ORDER BY r.updated_at DESC, o.name, r.name_lower"
        );
        Ok(self.sql.query(&sql, [owner_id, topic], repo_row)?)
    }

    /// The repos owner `owner_id` starred, newest star first, `limit` at most: all of them, or
    /// only the public (`Some(true)`) or the private ones.
    pub fn starred(&self, owner_id: &str, public: Option<bool>, limit: usize) -> Result<Vec<RepoRow>> {
        let only = match public {
            None => "",
            Some(true) => "AND r.visibility <> 'private'",
            Some(false) => "AND r.visibility = 'private'",
        };
        let sql = format!(
            "SELECT {REPO_COLS} FROM stars s JOIN repos r ON r.id = s.repo_id JOIN owners o ON o.id = r.owner_id WHERE s.owner_id = ? {only} \
             ORDER BY s.at DESC, r.id LIMIT ?"
        );
        Ok(self.sql.query(&sql, params![owner_id, limit as i64], repo_row)?)
    }

    pub fn count_repos(&self) -> Result<u64> {
        Ok(self.sql.query_row("SELECT COUNT(*) FROM repos", (), |r| r.get::<_, i64>(0))? as u64)
    }

    /// Rename, keeping a redirect from the old name.
    pub fn rename_repo(&self, r: &RepoRow, new_name: &str) -> Result<NameClaim> {
        let (new_lower, old_lower) = (new_name.to_ascii_lowercase(), r.name.to_ascii_lowercase());
        self.write(|c| {
            let taken = c
                .query_row("SELECT 1 FROM repos WHERE owner_id = ? AND name_lower = ? AND id <> ?", params![r.owner_id, new_lower, r.id], |_| Ok(()))
                .optional()?
                .is_some();
            if taken {
                return Ok(NameClaim::Taken);
            }
            if let Some(held) = held_by_old_name(c, &r.owner_id, &new_lower, &r.id)? {
                return Ok(NameClaim::Held(held));
            }
            c.execute("UPDATE repos SET name = ?, name_lower = ?, updated_at = ? WHERE id = ?", params![new_name, new_lower, now(), r.id])?;
            c.execute("DELETE FROM repo_redirects WHERE owner_id = ? AND name_lower = ?", params![r.owner_id, new_lower])?;
            if !r.name.eq_ignore_ascii_case(new_name) {
                c.execute(
                    "INSERT INTO repo_redirects (owner_id, name_lower, repo_id) VALUES (?, ?, ?) \
                     ON CONFLICT (owner_id, name_lower) DO UPDATE SET repo_id = excluded.repo_id",
                    params![r.owner_id, old_lower, r.id],
                )?;
            }
            Ok(NameClaim::Claimed)
        })
    }

    pub fn update_repo_settings(&self, r: &RepoRow) -> Result<()> {
        self.update_repo(r, None)
    }

    /// Write a repo's settings and, when given, replace its topics, in one write.
    pub fn update_repo(&self, r: &RepoRow, topics: Option<&[String]>) -> Result<()> {
        self.write(|c| {
            c.execute(
                "UPDATE repos SET description = ?, visibility = ?, default_branch = ?, land_policy = ?, required_checks = ?, \
                 land_methods = ?, default_land_method = ?, github = ?, import = ?, updated_at = ? WHERE id = ?",
                params![
                    r.description,
                    r.visibility.as_str(),
                    r.default_branch,
                    r.land_policy.as_str(),
                    json(&r.required_checks),
                    json(&r.land_methods),
                    r.default_land_method,
                    r.github.as_ref().map(json),
                    r.import.as_ref().map(json),
                    now(),
                    r.id
                ],
            )?;
            if let Some(topics) = topics {
                c.execute("DELETE FROM repo_topics WHERE repo_id = ?", [r.id.as_str()])?;
                for t in topics {
                    c.execute("INSERT INTO repo_topics (repo_id, topic) VALUES (?, ?)", [r.id.as_str(), t.as_str()])?;
                }
            }
            Ok(())
        })
    }

    pub fn touch_repo(&self, id: &str) -> Result<()> {
        self.sql.execute("UPDATE repos SET updated_at = ? WHERE id = ?", params![now(), id])?;
        Ok(())
    }

    pub fn delete_repo(&self, id: &str) -> Result<()> {
        self.write(|c| {
            // People's mutes of its pull requests and issues and subscriptions to them, while those still name them.
            c.execute(
                "DELETE FROM inbox_mutes WHERE subject_id IN (SELECT id FROM changes WHERE repo_id = ?) OR subject_id IN (SELECT id FROM work_items WHERE repo_id = ?)",
                [id, id],
            )?;
            c.execute(
                "DELETE FROM inbox_follows WHERE subject_id IN (SELECT id FROM changes WHERE repo_id = ?) OR subject_id IN (SELECT id FROM work_items WHERE repo_id = ?)",
                [id, id],
            )?;
            // Its releases and their files' rows (the files' objects go after, `Code::delete_repo`).
            c.execute("DELETE FROM release_assets WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM release_watches WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM attachments WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM releases WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM checks WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM check_reports WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM change_revisions WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM change_events WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM viewed_files WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM repo_watches WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM inbox_fanout WHERE repo_id = ?", [id])?;
            crate::milestones::forget_repo(c, id)?;
            crate::collaborators::forget_repo(c, id)?;
            c.execute("DELETE FROM change_closes WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM change_squash WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM review_requests WHERE change_id IN (SELECT id FROM changes WHERE repo_id = ?)", [id])?;
            c.execute("DELETE FROM changes WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM ci_results WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM ci_history WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM ci_counters WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM repo_summaries WHERE repo_id = ?", [id])?;
            crate::ci_runners::store::forget_repo(c, id)?;
            crate::ci_runners::hosted::store::forget_repo(c, id)?;
            Db::delete_repo_ci_runs(c, id)?;
            c.execute("DELETE FROM reviews WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM review_threads WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM review_comments WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM review_settings WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM work_items WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM note_issues WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM repo_redirects WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM queue_entries WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM repo_queue WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM owner_pins WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM stars WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM inbox WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM reactions WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM repo_topics WHERE repo_id = ?", [id])?;
            crate::feed::forget(c, id)?;
            c.execute("DELETE FROM audit WHERE repo_id = ?", [id])?;
            c.execute("DELETE FROM repos WHERE id = ?", [id])?;
            Ok(())
        })
    }

    // ── changes ──

    /// The repo's next number (changes and work items share one sequence). Inside a write: the
    /// row lock (Postgres) or the single writer (SQLite) keeps numbers unique.
    fn next_number(c: &Conn<'_>, repo_id: &str) -> code_sql::Result<i64> {
        c.query_row("UPDATE repos SET next_number = next_number + 1 WHERE id = ? RETURNING next_number - 1", [repo_id], |r| r.get(0))
    }

    /// Insert a change, promising its `change` event to the repo's webhooks in the same
    /// transaction (see [`crate::webhooks::Promises`]).
    pub fn insert_change(&self, id: &str, repo_id: &str, n: &NewChange) -> Result<crate::webhooks::Promises> {
        self.write(|c| {
            let number = Self::next_number(c, repo_id)?;
            let t = now();
            c.execute(
                "INSERT INTO changes (id, repo_id, number, title, body, author, state, base, head, revision, work_item, branch, \
                 base_branch, trusted, draft, opened_by, bot_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, repo_id, number, n.title, n.body, n.author, n.base, n.head, n.work_item, n.branch, n.base_branch, n.trusted, n.draft, n.opened_by, n.announced_by, t, t],
            )?;
            c.execute("INSERT INTO change_revisions (change_id, revision, base, head, created_at) VALUES (?, 1, ?, ?, ?)", params![id, n.base, n.head, t])?;
            crate::closes::sync(c, id, repo_id, n.body, n.opened_by)?;
            // Those watching the repo hear a person (or a bot) opened it.
            if let Some(by) = n.opened_by.or(n.announced_by) {
                crate::inbox::opened(c, "change", id, repo_id, by)?;
            }
            let mut p = crate::webhooks::Promises::default();
            p.promise(c, repo_id, "change", id, None)?;
            Ok(p)
        })
    }

    /// The person who opened a change made without one (a pushed branch's pusher), once.
    pub fn set_opened_by(&self, id: &str, owner_id: &str) -> Result<()> {
        self.write(|c| {
            // Once: those watching the repo hear a person opened it.
            if c.execute("UPDATE changes SET opened_by = ? WHERE id = ? AND opened_by IS NULL", params![owner_id, id])? == 1 {
                for repo in c.query("SELECT repo_id FROM changes WHERE id = ?", [id], |r| r.get::<_, String>(0))? {
                    crate::inbox::opened(c, "change", id, &repo, owner_id)?;
                }
            }
            Ok(())
        })
    }

    pub fn change(&self, id: &str) -> Result<Option<Change>> {
        let row = self.sql.query_row(&format!("SELECT {CHANGE_COLS} FROM changes WHERE id = ?"), [id], change_row).optional()?;
        row.map(|c| self.with_checks(c)).transpose()
    }

    pub fn change_by_number(&self, repo_id: &str, number: u64) -> Result<Option<Change>> {
        let row = self
            .sql
            .query_row(&format!("SELECT {CHANGE_COLS} FROM changes WHERE repo_id = ? AND number = ?"), params![repo_id, number as i64], change_row)
            .optional()?;
        row.map(|c| self.with_checks(c)).transpose()
    }

    /// The open (not landed or closed) change pushed as `branch`.
    pub fn change_by_branch(&self, repo_id: &str, branch: &str) -> Result<Option<Change>> {
        let row = self
            .sql
            .query_row(
                &format!(
                    "SELECT {CHANGE_COLS} FROM changes WHERE repo_id = ? AND branch = ? AND state NOT IN ('landed', 'closed') \
                     ORDER BY number DESC LIMIT 1"
                ),
                params![repo_id, branch],
                change_row,
            )
            .optional()?;
        row.map(|c| self.with_checks(c)).transpose()
    }

    pub fn changes(&self, repo_id: &str, state: Option<ChangeState>, limit: usize) -> Result<Vec<Change>> {
        let rows = self.sql.query(
            &format!("SELECT {CHANGE_COLS} FROM changes WHERE repo_id = ?1 AND (CAST(?2 AS TEXT) IS NULL OR state = ?2) ORDER BY number DESC LIMIT ?3"),
            params![repo_id, state.map(|s| s.as_str()), crate::db::limit(limit)],
            change_row,
        )?;
        rows.into_iter().map(|c| self.with_checks(c)).collect()
    }

    /// A page of a repo's changes, newest first: in any of `states` (none: every state), numbered
    /// below `before`, and whose title holds `q` (any case). What the changes list's route answers.
    /// A page of a repo's changes, newest first: what the change list's route answers.
    pub fn change_page(&self, repo_id: &str, f: &ChangeFilter<'_>, limit: usize) -> Result<Vec<Change>> {
        let mut sql = format!("SELECT {CHANGE_COLS} FROM changes WHERE repo_id = ?");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Text(repo_id.to_string())];
        let text = |s: &str| code_sql::Value::Text(s.to_string());
        if !f.states.is_empty() {
            sql.push_str(&format!(" AND state IN ({})", vec!["?"; f.states.len()].join(", ")));
            args.extend(f.states.iter().map(|s| text(s.as_str())));
        }
        if let Some(before) = f.before {
            sql.push_str(" AND number < ?");
            args.push(code_sql::Value::Int(before));
        }
        title_words(&mut sql, &mut args, f.q);
        if let Some(author) = f.author {
            // Whoever the list shows (the author roll recorded, or the account on its host), or the
            // person who opened it (a push's commits can carry another name than theirs).
            sql.push_str(
                " AND (LOWER(author) = LOWER(?) OR LOWER(COALESCE(host_author, '')) = LOWER(?) OR LOWER(COALESCE(github_author, '')) = LOWER(?) \
                 OR opened_by IN (SELECT id FROM owners WHERE LOWER(name) = LOWER(?)))",
            );
            args.extend([text(author), text(author), text(author), text(author)]);
        }
        if let Some(label) = f.label {
            sql.push_str(match self.sql.backend() {
                Backend::Sqlite => " AND EXISTS (SELECT 1 FROM json_each(labels) WHERE LOWER(value) = LOWER(?))",
                Backend::Postgres => " AND EXISTS (SELECT 1 FROM json_array_elements_text(labels::json) AS l(value) WHERE LOWER(l.value) = LOWER(?))",
            });
            args.push(text(label));
        }
        if let Some((kind, name)) = f.review_requested {
            // Waiting on them at the change's head, as the inbox's review requests are.
            sql.push_str(
                " AND EXISTS (SELECT 1 FROM review_requests rr WHERE rr.change_id = changes.id AND rr.reviewer_kind = ? \
                 AND LOWER(rr.reviewer_name) = LOWER(?) AND rr.reviewer_app = '' AND rr.done_at IS NULL AND rr.head = changes.head)",
            );
            args.extend([text(kind), text(name)]);
        }
        if let Some(name) = f.assignee {
            sql.push_str(" AND assignee IN (SELECT id FROM owners WHERE LOWER(name) = LOWER(?))");
            args.push(text(name));
        }
        if f.unassigned {
            sql.push_str(" AND assignee IS NULL");
        }
        if let Some(m) = f.milestone {
            m.push("changes", &mut sql, &mut args);
        }
        if let Some(draft) = f.draft {
            sql.push_str(" AND draft = ?");
            args.push(code_sql::Value::Int(draft as i64));
        }
        sql.push_str(&f.sort.map_or_else(|| " ORDER BY number DESC".to_string(), |s| s.order("changes", "change")));
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push(code_sql::Value::Int(crate::db::limit(limit)));
        args.push(code_sql::Value::Int(f.offset as i64));
        let mut rows = self.sql.query(&sql, args, change_row)?;
        let mut checks = self.checks_of(&rows.iter().map(|c| c.id.clone()).collect::<Vec<_>>())?;
        let mut bots = std::collections::HashMap::new();
        for c in &mut rows {
            c.checks = checks.remove(&c.id).unwrap_or_default();
            if let Some(bot) = &c.bot_id {
                if !bots.contains_key(bot) {
                    bots.insert(bot.clone(), crate::bots::assistant::change_bot(&self.sql, bot, repo_id)?);
                }
                c.bot = bots.get(bot).cloned();
            }
        }
        Ok(rows)
    }

    /// Open changes in every repo, oldest first: what a restarted daemon resumes checks for.
    pub fn open_changes(&self, limit: usize) -> Result<Vec<Change>> {
        let rows = self.sql.query(
            &format!("SELECT {CHANGE_COLS} FROM changes WHERE state = 'open' ORDER BY created_at LIMIT ?1"),
            [crate::db::limit(limit)],
            change_row,
        )?;
        rows.into_iter().map(|c| self.with_checks(c)).collect()
    }

    /// The newest waiting changes whose head none of roll's checks has said anything about yet
    /// (their checks aren't read).
    pub fn unchecked_changes(&self, limit: usize) -> Result<Vec<Change>> {
        Ok(self.sql.query(
            &format!(
                "SELECT {CHANGE_COLS} FROM changes WHERE state IN ('open', 'queued') \
                 AND NOT EXISTS (SELECT 1 FROM checks WHERE checks.change_id = changes.id AND checks.source = 'runner') ORDER BY updated_at DESC LIMIT ?1"
            ),
            [crate::db::limit(limit)],
            change_row,
        )?)
    }

    /// Changes that have a preview, in every repo.
    pub fn changes_with_preview(&self) -> Result<Vec<Change>> {
        let rows = self.sql.query(&format!("SELECT {CHANGE_COLS} FROM changes WHERE preview IS NOT NULL ORDER BY created_at"), (), change_row)?;
        rows.into_iter().map(|c| self.with_checks(c)).collect()
    }

    pub fn count_changes(&self, repo_id: &str, states: &[&str]) -> Result<u64> {
        let list = states.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
        let n: i64 = self.sql.query_row(&format!("SELECT COUNT(*) FROM changes WHERE repo_id = ? AND state IN ({list})"), [repo_id], |r| r.get(0))?;
        Ok(n as u64)
    }

    fn with_checks(&self, mut c: Change) -> Result<Change> {
        c.checks = self.checks(&c.id)?;
        if let Some(bot) = &c.bot_id {
            c.bot = Some(crate::bots::assistant::change_bot(&self.sql, bot, &c.repo_id)?);
        }
        Ok(c)
    }

    /// Append events to a change's timeline (`(kind, data)`), each numbered after the last, by `by`
    /// (a person's owner id).
    pub fn add_change_events(&self, change_id: &str, events: &[(&str, Value)], by: Option<&str>) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        self.write(|c| change_events_in(c, change_id, events, by))
    }

    /// A change's events, oldest first: `limit` of them, after `after` (a seq) when given, each with
    /// who did it by name now.
    pub fn change_events(&self, change_id: &str, after: Option<i64>, limit: i64) -> Result<Vec<ChangeEvent>> {
        Ok(self.sql.query(
            "SELECT seq, kind, at, (SELECT name FROM owners WHERE owners.id = change_events.by_id), data FROM change_events \
             WHERE change_id = ? AND seq > ? ORDER BY seq LIMIT ?",
            params![change_id, after.unwrap_or(0), limit],
            |r| {
                Ok(ChangeEvent {
                    seq: r.get(0)?,
                    kind: r.get(1)?,
                    at: r.get(2)?,
                    by: r.get(3)?,
                    data: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
                    outside: false,
                })
            },
        )?)
    }

    /// A change's revisions, newest first: `limit` of them, below `before` when given.
    pub fn change_revisions(&self, id: &str, before: Option<i64>, limit: i64) -> Result<Vec<ChangeRevision>> {
        Ok(self.sql.query(
            "SELECT revision, base, head, created_at, pushed_by FROM change_revisions WHERE change_id = ? AND revision < ? ORDER BY revision DESC LIMIT ?",
            params![id, before.unwrap_or(i64::MAX), limit],
            |r| Ok(ChangeRevision { revision: r.get(0)?, base: r.get(1)?, head: r.get(2)?, created_at: r.get(3)?, summary: String::new(), outside: false, by: None, pushed_by: r.get(4)? }),
        )?)
    }

    pub fn changes_for_work(&self, work_id: &str) -> Result<Vec<String>> {
        Ok(self.sql.query("SELECT id FROM changes WHERE work_item = ? ORDER BY number", [work_id], |r| r.get(0))?)
    }

    /// `by`: who pushed it, a `Credit` as stored.
    /// Auto-land on (by a person, an owner id) or off.
    pub fn set_auto_land(&self, id: &str, by: Option<&str>) -> Result<()> {
        self.sql.execute("UPDATE changes SET auto_land_by = ?, updated_at = ? WHERE id = ?", params![by, now(), id])?;
        Ok(())
    }

    /// The open (or, an attempt cut short, queued) changes of a repo with auto-land on.
    pub fn auto_land_changes(&self, repo_id: &str) -> Result<Vec<String>> {
        Ok(self.sql.query("SELECT id FROM changes WHERE repo_id = ? AND auto_land_by IS NOT NULL AND state IN ('open', 'queued')", [repo_id], |r| r.get(0))?)
    }

    /// An auto-land attempt's claim: queued, only at `head`, while open with auto-land on.
    pub fn claim_auto_land(&self, id: &str, head: &str) -> Result<bool> {
        Ok(self.sql.execute(
            "UPDATE changes SET state = 'queued', updated_at = ? WHERE id = ? AND state = 'open' AND head = ? AND auto_land_by IS NOT NULL",
            params![now(), id, head],
        )? == 1)
    }

    /// An attempt cut short (its node went away): open again, unless the queue has it.
    pub fn unclaim_auto_land(&self, id: &str) -> Result<bool> {
        Ok(self.sql.execute(
            "UPDATE changes SET state = 'open', updated_at = ? WHERE id = ? AND state = 'queued' AND auto_land_by IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM queue_entries q WHERE q.change_id = changes.id AND q.state NOT IN ('ejected', 'landed'))",
            params![now(), id],
        )? == 1)
    }

    pub fn revise_change(&self, id: &str, base: &str, head: &str, by: Option<&str>) -> Result<()> {
        self.revise_change_from(id, None, base, head, by).map(|_| ())
    }

    /// [`Db::revise_change`] only while its head is `from` (when given): false when it moved.
    pub fn revise_change_from(&self, id: &str, from: Option<&str>, base: &str, head: &str, by: Option<&str>) -> Result<bool> {
        self.write(|c| {
            let t = now();
            if let Some(from) = from {
                let now: Option<String> = c.query_row("SELECT head FROM changes WHERE id = ?", [id], |r| r.get(0)).optional()?;
                if now.as_deref() != Some(from) {
                    return Ok(false);
                }
            }
            let rev: i64 = c.query_row(
                "UPDATE changes SET base = ?, head = ?, revision = revision + 1, state = 'open', conflict = NULL, updated_at = ? \
                 WHERE id = ? RETURNING revision",
                params![base, head, t, id],
                |r| r.get(0),
            )?;
            c.execute("INSERT INTO change_revisions (change_id, revision, base, head, created_at, pushed_by) VALUES (?, ?, ?, ?, ?, ?)", params![id, rev, base, head, t, by])?;
            // Checks belong to a revision: a new one starts without results.
            c.execute("DELETE FROM checks WHERE change_id = ?", [id])?;
            c.execute("DELETE FROM check_reports WHERE change_id = ?", [id])?;
            Ok(true)
        })
    }

    /// The branch a host's merge request is into now (`None`: the default branch) and where its
    /// head left it: the change follows its merge request to another base, as one change. Its
    /// current revision's base moves with it (a retarget is no push), and a move between branches
    /// is a line on its timeline when `said` (the repo's default branch, for the line's words).
    /// `false`: it said that already.
    pub fn set_change_base(&self, id: &str, base_branch: Option<&str>, base: &str, said: Option<&str>) -> Result<bool> {
        self.write(|c| {
            let Some((was, was_base, revision)) =
                c.query_row("SELECT base_branch, base, revision FROM changes WHERE id = ?", [id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))).optional()?
            else {
                return Ok(false);
            };
            if was.as_deref() == base_branch && was_base == base {
                return Ok(false);
            }
            let t = now();
            c.execute("UPDATE changes SET base_branch = ?, base = ?, updated_at = ? WHERE id = ?", params![base_branch, base, t, id])?;
            c.execute("UPDATE change_revisions SET base = ? WHERE change_id = ? AND revision = ?", params![base, id, revision])?;
            if let Some(default_branch) = said.filter(|_| was.as_deref() != base_branch) {
                let data = serde_json::json!({ "from": was.as_deref().unwrap_or(default_branch), "to": base_branch.unwrap_or(default_branch) });
                let last: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_events WHERE change_id = ?", [id], |r| r.get(0))?;
                c.execute(
                    "INSERT INTO change_events (change_id, seq, kind, at, by_id, data) VALUES (?, ?, 'retargeted', ?, NULL, ?)",
                    params![id, last + 1, t, data.to_string()],
                )?;
            }
            Ok(true)
        })
    }

    pub fn set_change_state(&self, id: &str, state: ChangeState, landed_as: Option<&str>, conflict: Option<&ConflictInfo>) -> Result<()> {
        self.sql.execute(
            &format!("UPDATE changes SET state = ?, landed_as = COALESCE(?, landed_as), conflict = ?, updated_at = ?, {ENDED}, {ENDED_BY} WHERE id = ?"),
            params![state.as_str(), landed_as, conflict.map(json), now(), state.as_str(), state.as_str(), now(), state.as_str(), state.as_str(), None::<String>, id],
        )?;
        Ok(())
    }

    /// Open a closed change again, in one write with what decides it: still closed, and no other
    /// open change for its branch (a push between would have opened one). `Err(why)` when it can't.
    pub fn reopen_change(&self, id: &str) -> Result<std::result::Result<crate::webhooks::Promises, String>> {
        self.write(|c| {
            let row: Option<(String, String, Option<String>)> =
                c.query_row("SELECT state, repo_id, branch FROM changes WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let Some((state, repo, branch)) = row else { return Ok(Err("it's gone".to_string())) };
            if state != "closed" {
                return Ok(Err(format!("it's {state}, not closed")));
            }
            if let Some(b) = &branch {
                let other: Option<i64> = c
                    .query_row(
                        "SELECT number FROM changes WHERE repo_id = ? AND branch = ? AND id <> ? AND state NOT IN ('landed', 'closed') LIMIT 1",
                        params![repo, b, id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(n) = other {
                    return Ok(Err(format!("#{n} is open for {b}: it has the branch's pushes now")));
                }
            }
            c.execute("UPDATE changes SET state = 'open', updated_at = ?, ended_at = NULL, ended_by = NULL WHERE id = ?", params![now(), id])?;
            let mut p = crate::webhooks::Promises::default();
            p.promise(c, &repo, "change", id, None)?;
            Ok(Ok(p))
        })
    }

    /// [`Db::set_change_state`], promising the change's `change` event to the repo's webhooks in
    /// the same transaction (see [`crate::webhooks::Promises`]).
    /// `by`: the person who did it (closing, landing by hand), who isn't told of it in their inbox.
    pub fn set_change_state_promised(&self, id: &str, state: ChangeState, landed_as: Option<&str>, conflict: Option<&ConflictInfo>, by: Option<&str>) -> Result<crate::webhooks::Promises> {
        let conflict = conflict.map(json);
        self.write(|c| {
            let mut p = crate::webhooks::Promises::default();
            let was: Option<String> = c.query_row("SELECT state FROM changes WHERE id = ?", [id], |r| r.get(0)).optional()?;
            let repo: Option<String> = c
                .query_row(
                    &format!("UPDATE changes SET state = ?, landed_as = COALESCE(?, landed_as), conflict = ?, updated_at = ?, {ENDED}, {ENDED_BY} WHERE id = ? RETURNING repo_id"),
                    params![state.as_str(), landed_as, conflict, now(), state.as_str(), state.as_str(), now(), state.as_str(), state.as_str(), by, id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(repo) = repo {
                p.promise(c, &repo, "change", id, None)?;
                // Whoever opened it hears how it ended (the inbox), once: closing a closed change again
                // isn't news.
                match state {
                    _ if was.as_deref() == Some(state.as_str()) => {}
                    ChangeState::Landed => crate::inbox::outcome(c, id, &repo, "landed", by)?,
                    ChangeState::Closed => crate::inbox::outcome(c, id, &repo, "closed", by)?,
                    _ => {}
                }
            }
            Ok(p)
        })
    }

    /// Set a change's preview when it differs from the stored one, promising the `preview`
    /// event in the same transaction. `None` when the change doesn't exist or nothing changed;
    /// else the change's repo, the promise and the event's data.
    /// `teardown`: with `None` (the preview went), what its teardown said when it failed, kept for
    /// the change (a mark, [`Change::preview_teardown`]) and sent with the `preview` event.
    pub fn set_change_preview_promised(&self, id: &str, preview: Option<&Preview>, teardown: Option<&str>) -> Result<Option<(String, crate::webhooks::Promises, Value)>> {
        let new = preview.map(json);
        self.write(|c| {
            let row: Option<(String, Option<String>)> =
                c.query_row("SELECT repo_id, preview FROM changes WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let Some((repo, old)) = row else { return Ok(None) };
            let same = match (&old, &new) {
                (Some(a), Some(b)) => serde_json::from_str::<Value>(a).ok() == serde_json::from_str::<Value>(b).ok(),
                (None, None) => true,
                _ => false,
            };
            if same {
                return Ok(None);
            }
            c.execute("UPDATE changes SET preview = ?, updated_at = ? WHERE id = ?", params![new, now(), id])?;
            if preview.is_none() {
                crate::github::set_mark_in(c, &crate::github::teardown_key(id), teardown.unwrap_or(""))?;
                hold_gone_in(c, id, old.as_deref())?;
            }
            // What this update reached that the stored preview hadn't at its head (`became`): an
            // automation that posts "the preview is ready" filters on it, so it posts once a push,
            // not at every state, cost or screenshot change (a sleeping preview counts as up, so
            // waking isn't new either).
            let old: Option<Preview> = old.as_deref().and_then(|o| serde_json::from_str(o).ok());
            let mut became: Vec<&str> = Vec::new();
            for (what, at) in [("ready", Preview::up_at as fn(&Preview) -> Option<&str>), ("failed", Preview::failed_at), ("visual_change", Preview::visual_change_at)] {
                if let Some(head) = preview.and_then(at)
                    && old.as_ref().and_then(at) != Some(head)
                {
                    became.push(what);
                }
            }
            // Regressions come and go at one head (main's preview asleep, errors aging out): said
            // once a head, which a mark keeps across that.
            if let Some(head) = preview.and_then(Preview::regressions_at) {
                let said: Option<String> = c.query_row("SELECT head FROM preview_regressed WHERE change_id = ?", [id], |r| r.get(0)).optional()?;
                if said.as_deref() != Some(head) {
                    c.execute("INSERT INTO preview_regressed (change_id, head) VALUES (?, ?) ON CONFLICT (change_id) DO UPDATE SET head = excluded.head", params![id, head])?;
                    became.push("regressions");
                }
            }
            let mut p = crate::webhooks::Promises::default();
            let mut data = serde_json::json!({ "change": id, "preview": preview });
            if !became.is_empty() {
                data["became"] = serde_json::json!(became);
            }
            if let Some(t) = teardown.filter(|_| preview.is_none()) {
                data["teardown"] = serde_json::json!(t);
            }
            p.promise(c, &repo, "preview", id, Some(&data))?;
            Ok(Some((repo, p, data)))
        })
    }

    pub fn set_change_preview(&self, id: &str, preview: Option<&Preview>) -> Result<()> {
        let new = preview.map(json);
        self.write(|c| {
            let old: Option<Option<String>> = c.query_row("SELECT preview FROM changes WHERE id = ?", [id], |r| r.get(0)).optional()?;
            c.execute("UPDATE changes SET preview = ?, updated_at = ? WHERE id = ?", params![new, now(), id])?;
            if let (None, Some(old)) = (preview, old) {
                hold_gone_in(c, id, old.as_deref())?;
            }
            Ok(())
        })
    }

    /// roll previews' word on project `project`'s previews rules that are `required` (`rules`,
    /// none: off) on the repos it stands for (`repos`, by id): kept on each repo
    /// ([`RepoRow::preview_rules`]), and taken off every other repo that had them. The repos whose
    /// rules (every project's) changed.
    pub fn set_preview_rules(&self, project: &str, repos: &[String], rules: &[String]) -> Result<Vec<String>> {
        let mut rules: Vec<String> = crate::model::PREVIEW_RULES.into_iter().filter(|r| rules.iter().any(|x| x == r)).map(String::from).collect();
        rules.dedup();
        self.write(|c| {
            // The repos it held, and those it holds now.
            let had: Vec<(String, String)> = c.query("SELECT id, preview_rules FROM repos WHERE preview_rules IS NOT NULL", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut touch: Vec<(String, std::collections::BTreeMap<String, Vec<String>>)> = had
                .into_iter()
                .filter_map(|(id, j)| serde_json::from_str::<std::collections::BTreeMap<String, Vec<String>>>(&j).ok().filter(|m| m.contains_key(project)).map(|m| (id, m)))
                .collect();
            if !rules.is_empty() {
                for id in repos {
                    if touch.iter().any(|(t, _)| t == id) {
                        continue;
                    }
                    let Some(j) = c.query_row("SELECT preview_rules FROM repos WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()? else { continue };
                    touch.push((id.clone(), j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()));
                }
            }
            let mut changed = Vec::new();
            for (id, mut map) in touch {
                let before = map.clone();
                if rules.is_empty() || !repos.contains(&id) {
                    map.remove(project);
                } else {
                    map.insert(project.to_string(), rules.clone());
                }
                if map == before {
                    continue;
                }
                let stored = (!map.is_empty()).then(|| json(&map));
                c.execute("UPDATE repos SET preview_rules = ? WHERE id = ?", params![stored, id])?;
                changed.push(id);
            }
            Ok(changed)
        })
    }

    /// roll previews' word that project `project`'s own filters left change `id` out (`left`), or
    /// (`None`) that they don't: kept on its `preview_hold`. Whether that changed anything.
    pub fn set_preview_left_out(&self, id: &str, project: &str, left: Option<&PreviewLeftOut>) -> Result<bool> {
        self.write(|c| {
            let Some(mut hold) = held_in(c, id)? else { return Ok(false) };
            if hold.left_out.get(project) == left {
                return Ok(false);
            }
            match left {
                Some(l) => hold.left_out.insert(project.to_string(), l.clone()),
                None => hold.left_out.remove(project),
            };
            c.execute("UPDATE changes SET preview_hold = ? WHERE id = ?", params![json(&hold), id])?;
            Ok(true)
        })
    }

    /// The projects whose previews rules hold some repo's changes ([`Db::set_preview_rules`]).
    pub fn preview_rule_projects(&self) -> Result<Vec<String>> {
        let rows: Vec<String> = self.sql.query("SELECT preview_rules FROM repos WHERE preview_rules IS NOT NULL", (), |r| r.get(0))?;
        let mut out: Vec<String> = rows.iter().filter_map(|j| serde_json::from_str::<std::collections::BTreeMap<String, Vec<String>>>(j).ok()).flat_map(|m| m.into_keys()).collect();
        out.sort();
        out.dedup();
        Ok(out)
    }

    // ── checks ──

    /// The change's checks: roll's runner's (`checks`) and outside reports (`check_reports`, of
    /// the change's current revision only: a node of the previous release revising the change
    /// deletes only `checks`), by name. An outside report a node of the previous release left in
    /// `checks` counts only when `check_reports` has none from that source, and never with a
    /// decision or diagnosis (it may have overwritten a runner row's status and kept roll's).
    pub fn checks(&self, change_id: &str) -> Result<Vec<Check>> {
        let reports: Vec<Check> = self.sql.query(
            "SELECT r.name, r.status, r.source, r.url, r.summary, r.started_at, r.finished_at, r.decision, r.diagnosis FROM check_reports r \
             JOIN changes c ON c.id = r.change_id AND c.revision = r.revision WHERE r.change_id = ?",
            [change_id],
            check_row,
        )?;
        let checks = self.sql.query("SELECT name, status, source, url, summary, started_at, finished_at, decision, diagnosis FROM checks WHERE change_id = ?", [change_id], check_row)?;
        Ok(Self::checks_and_reports(checks, reports))
    }

    /// [`checks`](Self::checks) of several changes, by change.
    pub fn checks_of(&self, change_ids: &[String]) -> Result<std::collections::HashMap<String, Vec<Check>>> {
        let mut found: std::collections::HashMap<String, (Vec<Check>, Vec<Check>)> = Default::default();
        for (list, args) in crate::change_reads::in_lists(change_ids) {
            let of = |r: &Row<'_>| Ok((r.get::<_, String>(9)?, check_row(r)?));
            for (id, k) in self.sql.query(&format!("SELECT name, status, source, url, summary, started_at, finished_at, decision, diagnosis, change_id FROM checks WHERE change_id IN ({list})"), args.as_slice(), of)? {
                found.entry(id).or_default().0.push(k);
            }
            let reports = self.sql.query(
                &format!(
                    "SELECT r.name, r.status, r.source, r.url, r.summary, r.started_at, r.finished_at, r.decision, r.diagnosis, r.change_id FROM check_reports r \
                     JOIN changes c ON c.id = r.change_id AND c.revision = r.revision WHERE r.change_id IN ({list})"
                ),
                args.as_slice(),
                of,
            )?;
            for (id, k) in reports {
                found.entry(id).or_default().1.push(k);
            }
        }
        Ok(found.into_iter().map(|(id, (checks, reports))| (id, Self::checks_and_reports(checks, reports))).collect())
    }

    fn checks_and_reports(checks: Vec<Check>, reports: Vec<Check>) -> Vec<Check> {
        let mut all: Vec<Check> = checks
            .into_iter()
            .filter(|k| k.source == "runner" || !reports.iter().any(|r| r.source == k.source && r.name == k.name))
            .map(|k| if k.source == "runner" { k } else { Check { decision: None, diagnosis: None, ..k } })
            .collect();
        all.extend(reports);
        all.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| (a.source != "runner").cmp(&(b.source != "runner"))));
        all
    }

    /// Record checks of one source on a change, together. With `head`, only while the change is
    /// still at that head (`None` otherwise): a result for an older revision must not count for the
    /// new one. In the same transaction: the `check` events (each with its check as recorded) and
    /// the change's `change` event promised to the repo's webhooks, its host told, and a finished
    /// one on a bot's own head may queue the bot's turn (`bots::ways::on_checks`). The promises,
    /// and the bot owners to wake.
    pub(crate) fn upsert_checks(&self, change_id: &str, head: Option<&str>, checks: &[Check]) -> Result<Option<Checked>> {
        let Some(source) = checks.first().map(|k| k.source.as_str()) else { return Ok(None) };
        debug_assert!(checks.iter().all(|k| k.source == source));
        self.write(|c| {
            let current: Option<(String, String, i64)> = c.query_row("SELECT head, repo_id, revision FROM changes WHERE id = ?", [change_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            if let Some(head) = head
                && current.as_ref().map(|c| c.0.as_str()) != Some(head)
            {
                return Ok(None);
            }
            // roll's runner's checks are `checks` rows, one per name; an outside report is a
            // `check_reports` row of its own source, which never touches the runner's. A new result
            // replaces its row's decision and drops its diagnosis.
            let table = if source == "runner" { "checks" } else { "check_reports" };
            // A check that turns to failure tells whoever opened the change, once per failure.
            let was: std::collections::HashMap<String, String> =
                c.query(&format!("SELECT name, status FROM {table} WHERE change_id = ? AND source = ?"), params![change_id, source], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
            // A row of an earlier revision (one a node of the previous release didn't delete) is
            // replaced whole: nothing of it carries over.
            let revision = current.as_ref().map_or(0, |c| c.2);
            let mut rows = Vec::with_capacity(checks.len());
            for ch in checks {
                let decision = ch.decision.as_ref().map(|d| serde_json::to_string(d).unwrap_or_default());
                let mut row: Vec<code_sql::Value> = Vec::with_capacity(10);
                for v in params![change_id, ch.name, ch.status.as_str(), ch.source, ch.url, ch.summary, ch.started_at, ch.finished_at, decision] {
                    row.push(v.to_value()?.to_owned());
                }
                if source != "runner" {
                    row.push(code_sql::Value::Int(revision));
                }
                rows.push(row);
            }
            c.execute_many(
                if source == "runner" {
                    "INSERT INTO checks (change_id, name, status, source, url, summary, started_at, finished_at, decision) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (change_id, name) DO UPDATE SET status = excluded.status, source = excluded.source, \
                     url = COALESCE(excluded.url, checks.url), summary = COALESCE(excluded.summary, checks.summary), \
                     started_at = COALESCE(checks.started_at, excluded.started_at), finished_at = excluded.finished_at, decision = excluded.decision, \
                     diagnosis = NULL"
                } else {
                    "INSERT INTO check_reports (change_id, name, status, source, url, summary, started_at, finished_at, decision, revision) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (change_id, source, name) DO UPDATE SET status = excluded.status, \
                     url = CASE WHEN check_reports.revision = excluded.revision THEN COALESCE(excluded.url, check_reports.url) ELSE excluded.url END, \
                     summary = CASE WHEN check_reports.revision = excluded.revision THEN COALESCE(excluded.summary, check_reports.summary) ELSE excluded.summary END, \
                     started_at = CASE WHEN check_reports.revision = excluded.revision THEN COALESCE(check_reports.started_at, excluded.started_at) ELSE excluded.started_at END, \
                     finished_at = excluded.finished_at, decision = excluded.decision, diagnosis = NULL, revision = excluded.revision"
                },
                rows.iter(),
            )?;
            let mut p = crate::webhooks::Promises::default();
            let Some((at, repo, _)) = &current else { return Ok(Some((p, vec![], vec![]))) };
            let failed = checks.iter().any(|k| k.status == CheckStatus::Failure);
            if checks.iter().any(|k| k.status == CheckStatus::Failure && was.get(&k.name).map(String::as_str) != Some(CheckStatus::Failure.as_str())) {
                crate::inbox::outcome(c, change_id, repo, "failed", None)?;
            }
            let recorded = c.query(
                &format!("SELECT name, status, source, url, summary, started_at, finished_at, decision, diagnosis FROM {table} WHERE change_id = ? AND source = ?"),
                params![change_id, source],
                check_row,
            )?;
            for ch in checks {
                let Some(row) = recorded.iter().find(|r| r.name == ch.name) else { continue };
                p.promise(c, repo, "check", change_id, Some(&json!({ "change": change_id, "check": row })))?;
            }
            p.promise(c, repo, "change", change_id, None)?;
            // GitHub's own is no news to it.
            if source != "github" {
                let ended = source != "runner" || recorded.iter().all(|r| r.status.finished());
                crate::github::outbox::queue_checks(c, repo, change_id, failed || ended)?;
            }
            crate::hosts::outbox::queue_checks(c, repo, change_id, checks.iter().map(|k| (k.source.as_str(), k.name.as_str())))?;
            let (wake, kept) = crate::bots::ways::on_checks(c, &mut p, change_id, at, checks)?;
            Ok(Some((p, wake, kept)))
        })
    }

    /// Where a change is, without its checks: its repo, its head, its state.
    pub fn change_at(&self, id: &str) -> Result<Option<(String, String, ChangeState)>> {
        let at: Option<(String, String, String)> = self.sql.query_row("SELECT repo_id, head, state FROM changes WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        Ok(at.and_then(|(repo, head, state)| Some((repo, head, ChangeState::parse(&state)?))))
    }

    /// Keep a model's read of a failed check, while the change is still at `head` and the check
    /// still failed there: promises the `check` event. `None` when it moved on.
    pub fn set_check_diagnosis(&self, change_id: &str, head: &str, name: &str, d: &crate::model::Diagnosis) -> Result<Option<crate::webhooks::Promises>> {
        let text = serde_json::to_string(d).unwrap_or_default();
        self.write(|c| {
            let repo: Option<String> = c.query_row("SELECT repo_id FROM changes WHERE id = ? AND head = ?", params![change_id, head], |r| r.get(0)).optional()?;
            let Some(repo) = repo else { return Ok(None) };
            let n = c.execute("UPDATE checks SET diagnosis = ? WHERE change_id = ? AND source = 'runner' AND name = ? AND status = 'failure'", params![text, change_id, name])?;
            if n == 0 {
                return Ok(None);
            }
            let row = c.query_row(
                "SELECT name, status, source, url, summary, started_at, finished_at, decision, diagnosis FROM checks WHERE change_id = ? AND source = 'runner' AND name = ?",
                params![change_id, name],
                check_row,
            )?;
            let mut p = crate::webhooks::Promises::default();
            p.promise(c, &repo, "check", change_id, Some(&json!({ "change": change_id, "check": row })))?;
            crate::github::outbox::queue_checks(c, &repo, change_id, false)?;
            Ok(Some(p))
        })
    }

    // ── work items ──

    /// Claimed items whose lease ran out go back to `open` (inside a write).
    fn expire_in(c: &Conn<'_>, repo_id: Option<&str>) -> code_sql::Result<()> {
        c.execute(
            "UPDATE work_items SET state = 'open', claimed_by = NULL, lease_until = NULL, updated_at = ?1 \
             WHERE state = 'claimed' AND lease_until < ?1 AND (CAST(?2 AS TEXT) IS NULL OR repo_id = ?2)",
            params![now(), repo_id],
        )?;
        Ok(())
    }

    /// Before reading work items: leases that ran out are expired, so an expired lease reads
    /// as open. A read looks for one first; only then is it a write.
    fn expire_leases(&self, repo_id: Option<&str>) -> Result<()> {
        let expired = self
            .sql
            .query_row(
                "SELECT 1 FROM work_items WHERE state = 'claimed' AND lease_until < ?1 AND (CAST(?2 AS TEXT) IS NULL OR repo_id = ?2) LIMIT 1",
                params![now(), repo_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if expired {
            self.write(|c| Self::expire_in(c, repo_id))?;
        }
        Ok(())
    }

    pub fn insert_work(&self, id: &str, repo_id: &str, w: &NewWork) -> Result<()> {
        let labels = json(&w.labels);
        self.write(|c| {
            let number = Self::next_number(c, repo_id)?;
            let t = now();
            c.execute(
                "INSERT INTO work_items (id, repo_id, number, title, body, labels, priority, state, source, github_url, \
                 outside, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, repo_id, number, w.title, w.body, labels, w.priority, w.state.as_str(), w.source, w.github_url, w.outside as i64, t, t],
            )?;
            Ok(())
        })
    }

    fn with_changes(&self, mut w: WorkItem) -> Result<WorkItem> {
        // The changes that do it, and those that say they close it ("Fixes #12").
        // Only its own repo's: another repo's change (a private one's title) isn't the issue's readers' to see.
        w.linked = self.sql.query(
            "SELECT id, number, title, state FROM changes WHERE (work_item = ?1 OR id IN (SELECT change_id FROM change_closes WHERE work_id = ?1)) AND repo_id = ?2 ORDER BY number",
            [w.id.as_str(), w.repo_id.as_str()],
            |r| {
            Ok(crate::model::LinkedChange { id: r.get(0)?, number: r.get::<_, i64>(1)? as u64, title: r.get(2)?, state: r.get(3)? })
        })?;
        w.changes = w.linked.iter().map(|c| c.id.clone()).collect();
        let owner: Option<String> = self.sql.query_row("SELECT owner_id FROM repos WHERE id = ?", [w.repo_id.as_str()], |r| r.get(0)).optional()?;
        w.assignee = w.assignee_id.as_deref().map(|id| crate::bots::ways::work_person(&self.sql, id, owner.as_deref())).transpose()?.flatten();
        w.delegate = w.delegate_id.as_deref().map(|id| crate::bots::ways::work_person(&self.sql, id, owner.as_deref())).transpose()?.flatten();
        w.author = w.opened_by.as_deref().map(|id| crate::bots::ways::work_person(&self.sql, id, owner.as_deref())).transpose()?.flatten();
        // The issues it waits on that are still open: a list marks it blocked without reading each.
        w.blocked = self.sql.query_row(
            "SELECT COUNT(*) FROM work_blockers b JOIN work_items o ON o.id = b.blocked_by WHERE b.work_id = ? AND o.state NOT IN ('done', 'closed')",
            [w.id.as_str()],
            |r| r.get::<_, i64>(0),
        )? as u32;
        Ok(w)
    }

    /// [`with_changes`](Self::with_changes) of several items of one repo, asked for together.
    fn with_changes_all(&self, repo_id: &str, mut rows: Vec<WorkItem>) -> Result<Vec<WorkItem>> {
        use crate::change_reads::in_lists;
        let ids: Vec<String> = rows.iter().map(|w| w.id.clone()).collect();
        let mut linked: std::collections::HashMap<String, std::collections::BTreeMap<u64, crate::model::LinkedChange>> = Default::default();
        let mut blocked: std::collections::HashMap<String, u32> = Default::default();
        for (list, args) in in_lists(&ids) {
            for sql in [
                format!("SELECT work_item, id, number, title, state FROM changes WHERE work_item IN ({list}) AND repo_id = ?"),
                format!("SELECT k.work_id, c.id, c.number, c.title, c.state FROM change_closes k JOIN changes c ON c.id = k.change_id WHERE k.work_id IN ({list}) AND c.repo_id = ?"),
            ] {
                let mut args = args.clone();
                args.push(repo_id.to_string());
                let found: Vec<(String, crate::model::LinkedChange)> = self.sql.query(&sql, args, |r| {
                    Ok((r.get(0)?, crate::model::LinkedChange { id: r.get(1)?, number: r.get::<_, i64>(2)? as u64, title: r.get(3)?, state: r.get(4)? }))
                })?;
                for (work, c) in found {
                    linked.entry(work).or_default().insert(c.number, c);
                }
            }
            let waiting: Vec<(String, i64)> = self.sql.query(
                &format!("SELECT b.work_id, COUNT(*) FROM work_blockers b JOIN work_items o ON o.id = b.blocked_by WHERE b.work_id IN ({list}) AND o.state NOT IN ('done', 'closed') GROUP BY b.work_id"),
                args,
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            blocked.extend(waiting.into_iter().map(|(work, n)| (work, n as u32)));
        }
        let owner: Option<String> = self.sql.query_row("SELECT owner_id FROM repos WHERE id = ?", [repo_id], |r| r.get(0)).optional()?;
        let named: std::collections::BTreeSet<&str> = rows.iter().flat_map(|w| [&w.assignee_id, &w.delegate_id, &w.opened_by]).filter_map(|id| id.as_deref()).collect();
        let people = crate::bots::ways::work_people(&self.sql, &named.into_iter().collect::<Vec<_>>(), owner.as_deref())?;
        let person = |id: &Option<String>| id.as_deref().and_then(|id| people.get(id).cloned());
        for w in &mut rows {
            w.linked = linked.remove(&w.id).unwrap_or_default().into_values().collect();
            w.changes = w.linked.iter().map(|c| c.id.clone()).collect();
            (w.assignee, w.delegate, w.author) = (person(&w.assignee_id), person(&w.delegate_id), person(&w.opened_by));
            w.blocked = blocked.get(&w.id).copied().unwrap_or(0);
        }
        Ok(rows)
    }

    /// The person who opened an issue made through the API (a person's call), once.
    pub fn set_work_opened_by(&self, id: &str, owner_id: &str) -> Result<()> {
        self.write(|c| {
            // Once: those watching the repo hear a person opened it.
            if c.execute("UPDATE work_items SET opened_by = ? WHERE id = ? AND opened_by IS NULL", params![owner_id, id])? == 1 {
                for repo in c.query("SELECT repo_id FROM work_items WHERE id = ?", [id], |r| r.get::<_, String>(0))? {
                    crate::inbox::opened(c, "work", id, &repo, owner_id)?;
                }
            }
            Ok(())
        })
    }

    pub fn work(&self, id: &str) -> Result<Option<WorkItem>> {
        self.expire_leases(None)?;
        let row = self.sql.query_row(&format!("SELECT {WORK_COLS} FROM work_items WHERE id = ?"), [id], work_row).optional()?;
        row.map(|w| self.with_changes(w)).transpose()
    }

    pub fn work_by_number(&self, repo_id: &str, number: u64) -> Result<Option<WorkItem>> {
        self.expire_leases(Some(repo_id))?;
        let row = self
            .sql
            .query_row(&format!("SELECT {WORK_COLS} FROM work_items WHERE repo_id = ? AND number = ?"), params![repo_id, number as i64], work_row)
            .optional()?;
        row.map(|w| self.with_changes(w)).transpose()
    }

    pub fn work_items(&self, repo_id: &str, state: Option<WorkState>, label: Option<&str>, limit: usize) -> Result<Vec<WorkItem>> {
        self.expire_leases(Some(repo_id))?;
        let has_label = match self.sql.backend() {
            Backend::Sqlite => "EXISTS (SELECT 1 FROM json_each(labels) WHERE value = ?3)",
            Backend::Postgres => "EXISTS (SELECT 1 FROM json_array_elements_text(labels::json) AS l(value) WHERE l.value = ?3)",
        };
        let rows = self.sql.query(
            &format!(
                "SELECT {WORK_COLS} FROM work_items WHERE repo_id = ?1 AND (CAST(?2 AS TEXT) IS NULL OR state = ?2) \
                 AND (CAST(?3 AS TEXT) IS NULL OR {has_label}) \
                 ORDER BY CASE state WHEN 'claimed' THEN 0 WHEN 'open' THEN 1 WHEN 'review' THEN 2 ELSE 3 END, priority, number \
                 LIMIT ?4"
            ),
            params![repo_id, state.map(|s| s.as_str()), label, crate::db::limit(limit)],
            work_row,
        )?;
        rows.into_iter().map(|w| self.with_changes(w)).collect()
    }

    /// A page of a repo's work items. Only finished items (done, closed) come newest first;
    /// anything else in the board's order (claimed, open, review, the rest; then priority and
    /// number). What the work list's route answers.
    pub fn work_page(&self, repo_id: &str, f: &WorkFilter<'_>, limit: usize) -> Result<Vec<WorkItem>> {
        self.expire_leases(Some(repo_id))?;
        let mut sql = format!("SELECT {WORK_COLS} FROM work_items WHERE repo_id = ?");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Text(repo_id.to_string())];
        let text = |s: &str| code_sql::Value::Text(s.to_string());
        if !f.states.is_empty() {
            sql.push_str(&format!(" AND state IN ({})", vec!["?"; f.states.len()].join(", ")));
            args.extend(f.states.iter().map(|s| text(s.as_str())));
        }
        if let Some(label) = f.label {
            sql.push_str(match self.sql.backend() {
                Backend::Sqlite => " AND EXISTS (SELECT 1 FROM json_each(labels) WHERE LOWER(value) = LOWER(?))",
                Backend::Postgres => " AND EXISTS (SELECT 1 FROM json_array_elements_text(labels::json) AS l(value) WHERE LOWER(l.value) = LOWER(?))",
            });
            args.push(text(label));
        }
        // People are kept by owner id: found by their name now.
        for (column, name) in [("opened_by", f.author), ("assignee", f.assignee)] {
            if let Some(name) = name {
                sql.push_str(&format!(" AND {column} IN (SELECT id FROM owners WHERE LOWER(name) = LOWER(?))"));
                args.push(text(name));
            }
        }
        if f.unassigned {
            sql.push_str(" AND assignee IS NULL");
        }
        if let Some(m) = f.milestone {
            m.push("work_items", &mut sql, &mut args);
        }
        if let Some(before) = f.before {
            sql.push_str(" AND number < ?");
            args.push(code_sql::Value::Int(before));
        }
        title_words(&mut sql, &mut args, f.q);
        let finished = !f.states.is_empty() && f.states.iter().all(|s| matches!(s, WorkState::Done | WorkState::Closed));
        match f.sort {
            Some(s) => sql.push_str(&s.order("work_items", "work")),
            None if finished => sql.push_str(" ORDER BY number DESC"),
            None => sql.push_str(" ORDER BY CASE state WHEN 'claimed' THEN 0 WHEN 'open' THEN 1 WHEN 'review' THEN 2 ELSE 3 END, priority, number"),
        }
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push(code_sql::Value::Int(crate::db::limit(limit)));
        args.push(code_sql::Value::Int(f.offset as i64));
        let rows = self.sql.query(&sql, args, work_row)?;
        self.with_changes_all(repo_id, rows)
    }

    pub fn count_work(&self, repo_id: &str, states: &[&str]) -> Result<u64> {
        self.expire_leases(Some(repo_id))?;
        let list = states.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
        let n: i64 = self.sql.query_row(&format!("SELECT COUNT(*) FROM work_items WHERE repo_id = ? AND state IN ({list})"), [repo_id], |r| r.get(0))?;
        Ok(n as u64)
    }

    pub fn work_by_source(&self, repo_id: &str, source: &str) -> Result<Option<WorkItem>> {
        let row = self
            .sql
            .query_row(&format!("SELECT {WORK_COLS} FROM work_items WHERE repo_id = ? AND source = ?"), params![repo_id, source], work_row)
            .optional()?;
        row.map(|w| self.with_changes(w)).transpose()
    }

    /// Lease the highest-priority (then oldest) open item that has every label in `labels`.
    /// One write, so of agents claiming at once (on any node) each item goes to exactly one.
    pub fn claim(&self, repo_id: &str, agent: &str, labels: &[String], lease_s: i64) -> Result<Option<String>> {
        self.write(|c| {
            Self::expire_in(c, Some(repo_id))?;
            let candidates: Vec<(String, String)> = c.query(
                "SELECT id, labels FROM work_items WHERE repo_id = ? AND state = 'open' ORDER BY priority, number LIMIT 1000",
                [repo_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let pick = candidates.into_iter().find(|(_, l)| {
                let have: Vec<String> = serde_json::from_str(l).unwrap_or_default();
                labels.iter().all(|want| have.iter().any(|h| h.eq_ignore_ascii_case(want)))
            });
            let Some((id, _)) = pick else { return Ok(None) };
            let t = now();
            let n = c.execute(
                "UPDATE work_items SET state = 'claimed', claimed_by = ?, lease_until = ?, lease_s = ?, updated_at = ? WHERE id = ? AND state = 'open'",
                params![agent, t + lease_s, lease_s, t, id],
            )?;
            Ok((n == 1).then_some(id))
        })
    }

    /// The lease length the item was claimed with.
    pub fn lease_len(&self, id: &str) -> Result<Option<i64>> {
        Ok(self.sql.query_row("SELECT lease_s FROM work_items WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten())
    }

    /// Renew `claimant`'s lease on a work item to `until`, only while they still hold it (claimed
    /// by them, lease not run out). One statement, so it never revives or overwrites a claim
    /// that moved meanwhile. True if renewed.
    pub fn renew_lease(&self, id: &str, claimant: &str, until: i64) -> Result<bool> {
        let t = now();
        let n = self.sql.execute(
            "UPDATE work_items SET lease_until = ?, updated_at = ? WHERE id = ? AND state = 'claimed' AND claimed_by = ? AND lease_until >= ?",
            params![until, t, id, claimant, t],
        )?;
        Ok(n == 1)
    }

    pub fn set_lease_len(&self, id: &str, lease_s: i64) -> Result<()> {
        self.sql.execute("UPDATE work_items SET lease_s = ? WHERE id = ?", params![lease_s, id])?;
        Ok(())
    }

    pub fn update_work(&self, w: &WorkItem) -> Result<()> {
        self.sql.execute(
            "UPDATE work_items SET title = ?, body = ?, labels = ?, priority = ?, state = ?, claimed_by = ?, lease_until = ?, \
             github_url = ?, outside = ?, duplicate_of = ?, updated_at = ? WHERE id = ?",
            params![w.title, w.body, json(&w.labels), w.priority, w.state.as_str(), w.claimed_by, w.lease_until, w.github_url, w.outside as i64, w.duplicate_of, now(), w.id],
        )?;
        Ok(())
    }

    pub fn set_import(&self, repo_id: &str, import: Option<&Value>) -> Result<()> {
        self.sql.execute("UPDATE repos SET import = ?, updated_at = ? WHERE id = ?", params![import.map(json), now(), repo_id])?;
        Ok(())
    }

    // ── change flags ──

    /// A change's title, body, draft and labels; `by` (a person's owner id) wrote them.
    pub fn update_change_meta(&self, id: &str, title: Option<&str>, body: Option<&str>, draft: Option<bool>, labels: Option<&[String]>, by: Option<&str>) -> Result<()> {
        let labels = labels.map(|l| serde_json::to_string(l).unwrap_or_else(|_| "[]".into()));
        let t = now();
        self.write(|c| {
            c.execute(
                "UPDATE changes SET title = COALESCE(?, title), body = COALESCE(?, body), draft = COALESCE(?, draft), labels = COALESCE(?, labels), updated_at = ? WHERE id = ?",
                params![title, body, draft, labels, t, id],
            )?;
            // What it says it closes, as its words read now.
            if body.is_some() {
                for (repo, body) in c.query("SELECT repo_id, body FROM changes WHERE id = ?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                    crate::closes::sync(c, id, &repo, &body, by)?;
                }
            }
            Ok(())
        })
    }

    /// The change does work item `work_id` (as if it had been opened with it): it links the
    /// change unless it does another one already, and the item moves to `review` if it was open
    /// or claimed. False when the change does another item.
    pub fn link_work(&self, change_id: &str, work_id: &str) -> Result<bool> {
        let t = now();
        self.write(|c| {
            let linked = c.execute(
                "UPDATE changes SET work_item = ?1, updated_at = ?2 WHERE id = ?3 AND (work_item IS NULL OR work_item = ?1)",
                params![work_id, t, change_id],
            )?;
            if linked == 0 {
                return Ok(false);
            }
            c.execute(
                "UPDATE work_items SET state = 'review', lease_until = NULL, updated_at = ? WHERE id = ? AND state IN ('open', 'claimed')",
                params![t, work_id],
            )?;
            Ok(true)
        })
    }

    /// A writer approved running `head` of an untrusted change: `false` (nothing approved) when
    /// the change's head is no longer `head`. Approval is per head.
    pub fn approve_run(&self, id: &str, head: &str) -> Result<bool> {
        Ok(self.sql.execute("UPDATE changes SET run_approved_head = ?, updated_at = ? WHERE id = ? AND head = ?", params![head, now(), id, head])? > 0)
    }

    // ── merge queue ──

    /// Queue a change at the back of its lane. An already active entry is returned as it is.
    /// One write: the check, the position (`MAX(seq) + 1`) and the insert are atomic with other
    /// nodes enqueueing. `credit` is whose profile its landing counts on ([`crate::profile::Credit`]).
    pub fn enqueue(&self, id: &str, repo_id: &str, change_id: &str, lane: Lane, by: Option<&str>, credit: Option<&str>) -> Result<EntryRow> {
        self.write(|c| {
            let existing = c
                .query_row(
                    &format!("SELECT {ENTRY_COLS} FROM queue_entries WHERE change_id = ? AND state NOT IN ('ejected', 'landed')"),
                    [change_id],
                    entry_row,
                )
                .optional()?;
            if let Some(e) = existing {
                return Ok(e);
            }
            let t = now();
            c.execute(
                "INSERT INTO queue_entries (id, change_id, repo_id, seq, lane, state, enqueued_by, credit, enqueued_at, updated_at) \
                 VALUES (?, ?, ?, (SELECT COALESCE(MAX(seq), 0) + 1 FROM queue_entries), ?, 'waiting', ?, ?, ?, ?)",
                params![id, change_id, repo_id, lane.as_str(), by, credit, t, t],
            )?;
            c.query_row(&format!("SELECT {ENTRY_COLS} FROM queue_entries WHERE id = ?"), [id], entry_row)
        })
    }

    /// Whose profile entry `id`'s landing counts on, as stored at [`Db::enqueue`].
    pub fn entry_credit(&self, id: &str) -> Result<Option<String>> {
        Ok(self.sql.query_row("SELECT credit FROM queue_entries WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    /// [`entry_for_change`](Self::entry_for_change) of several changes of a repo, by change, each
    /// active one with its [`position`](Self::position).
    pub fn entries_of(&self, repo_id: &str, change_ids: &[String]) -> Result<std::collections::HashMap<String, (EntryRow, Option<u64>)>> {
        let mut out = std::collections::HashMap::new();
        for (list, args) in crate::change_reads::in_lists(change_ids) {
            // A change's latest last, so it's the one that stays.
            let rows = self.sql.query(
                &format!("SELECT {ENTRY_COLS} FROM queue_entries WHERE change_id IN ({list}) ORDER BY (state NOT IN ('ejected', 'landed')), seq"),
                args,
                entry_row,
            )?;
            out.extend(rows.into_iter().map(|e| (e.change_id.clone(), (e, None))));
        }
        if out.values().any(|(e, _)| e.state.active()) {
            for (ahead, e) in self.active_entries(repo_id)?.into_iter().enumerate() {
                if let Some(found) = out.get_mut(&e.change_id).filter(|(f, _)| f.id == e.id) {
                    found.1 = Some(ahead as u64 + 1);
                }
            }
        }
        Ok(out)
    }

    /// The change's latest entry (the active one, or the last one that finished).
    pub fn entry_for_change(&self, change_id: &str) -> Result<Option<EntryRow>> {
        Ok(self
            .sql
            .query_row(
                &format!(
                    "SELECT {ENTRY_COLS} FROM queue_entries WHERE change_id = ? \
                     ORDER BY (state NOT IN ('ejected', 'landed')) DESC, seq DESC LIMIT 1"
                ),
                [change_id],
                entry_row,
            )
            .optional()?)
    }

    /// Active entries in queue order.
    pub fn active_entries(&self, repo_id: &str) -> Result<Vec<EntryRow>> {
        Ok(self.sql.query(
            &format!("SELECT {ENTRY_COLS} FROM queue_entries WHERE repo_id = ? AND state NOT IN ('ejected', 'landed') ORDER BY {QUEUE_ORDER}"),
            [repo_id],
            entry_row,
        )?)
    }

    /// 1-based place of an active entry in queue order.
    pub fn position(&self, e: &EntryRow) -> Result<u64> {
        let rank = if e.state == EntryState::Waiting { 2 } else { 0 } + if e.lane == Lane::Urgent { 0 } else { 1 };
        let ahead: i64 = self.sql.query_row(
            &format!(
                "SELECT COUNT(*) FROM queue_entries WHERE repo_id = ?1 AND state NOT IN ('ejected', 'landed') AND \
                 ({QUEUE_RANK} < ?2 OR ({QUEUE_RANK} = ?2 AND seq < ?3))"
            ),
            params![e.repo_id, rank, e.seq],
            |r| r.get(0),
        )?;
        Ok(ahead as u64 + 1)
    }

    /// Records `changesets` (`cs_…`) as written by someone who can't push (MCP's lockdown).
    pub fn mark_outside(&self, repo_id: &str, changesets: &[String]) -> Result<()> {
        // A few hundred in a write of one statement: none holds its connection for long.
        for some in changesets.chunks(200) {
            let rows = vec!["(?, ?)"; some.len()].join(", ");
            let args: Vec<&str> = some.iter().flat_map(|cs| [repo_id, cs.as_str()]).collect();
            self.sql.execute(&format!("INSERT INTO outside_changesets (repo_id, changeset) VALUES {rows} ON CONFLICT (repo_id, changeset) DO NOTHING"), args)?;
        }
        Ok(())
    }

    /// Which of `changesets` (`cs_…`) someone who can't push wrote.
    pub fn outside_of(&self, repo_id: &str, changesets: &[String]) -> Result<std::collections::HashSet<String>> {
        let mut out = std::collections::HashSet::new();
        for chunk in changesets.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let mut args: Vec<String> = vec![repo_id.to_string()];
            args.extend(chunk.iter().cloned());
            let rows: Vec<String> = self.sql.query(&format!("SELECT changeset FROM outside_changesets WHERE repo_id = ? AND changeset IN ({marks})"), args, |r| r.get(0))?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// An open (or queued) change into the default branch whose head is `head`: what a landing
    /// there of that head is the landing of. One into another branch (a host's merge request
    /// there) with the same head isn't: landing its head on the default branch is another change.
    pub fn change_by_head(&self, repo_id: &str, head: &str) -> Result<Option<Change>> {
        let row = self
            .sql
            .query_row(
                &format!("SELECT {CHANGE_COLS} FROM changes WHERE repo_id = ? AND head = ? AND state IN ('open', 'queued') AND base_branch IS NULL ORDER BY number DESC LIMIT 1"),
                params![repo_id, head],
                change_row,
            )
            .optional()?;
        row.map(|c| self.with_checks(c)).transpose()
    }

    /// The first `limit` waiting entries, in queue order.
    pub fn waiting_entries(&self, repo_id: &str, limit: usize) -> Result<Vec<EntryRow>> {
        Ok(self.sql.query(
            &format!("SELECT {ENTRY_COLS} FROM queue_entries WHERE repo_id = ? AND state = 'waiting' ORDER BY {QUEUE_ORDER} LIMIT ?"),
            params![repo_id, crate::db::limit(limit)],
            entry_row,
        )?)
    }

    /// Entries that left the queue most recently.
    pub fn finished_entries(&self, repo_id: &str, limit: usize) -> Result<Vec<EntryRow>> {
        Ok(self.sql.query(
            &format!(
                "SELECT {ENTRY_COLS} FROM queue_entries WHERE repo_id = ? AND state IN ('ejected', 'landed') \
                 ORDER BY finished_at DESC NULLS LAST, seq DESC LIMIT ?"
            ),
            params![repo_id, crate::db::limit(limit)],
            entry_row,
        )?)
    }

    /// Changes in a repo's merge queue.
    pub fn queue_depth(&self, repo_id: &str) -> Result<u64> {
        let n: i64 =
            self.sql.query_row("SELECT COUNT(*) FROM queue_entries WHERE repo_id = ? AND state NOT IN ('ejected', 'landed')", [repo_id], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Repos with something in their queue.
    pub fn queued_repos(&self) -> Result<Vec<String>> {
        Ok(self.sql.query("SELECT DISTINCT repo_id FROM queue_entries WHERE state NOT IN ('ejected', 'landed')", (), |r| r.get(0))?)
    }

    /// Move an active entry to `state` (with its batch, and the changeset it lands as).
    pub fn set_entry(&self, id: &str, state: EntryState, batch_id: Option<&str>, landed_as: Option<&str>) -> Result<()> {
        self.sql.execute(
            "UPDATE queue_entries SET state = ?, batch_id = ?, landed_as = ?, updated_at = ? \
             WHERE id = ? AND state NOT IN ('ejected', 'landed')",
            params![state.as_str(), batch_id, landed_as, now(), id],
        )?;
        Ok(())
    }

    /// Take an entry out of the queue for good. `false` if it already left.
    pub fn finish_entry(&self, id: &str, state: EntryState, error: Option<&str>, landed_as: Option<&str>) -> Result<bool> {
        self.finish_entry_with(id, state, error, None, landed_as)
    }

    /// [`finish_entry`](Self::finish_entry), with the output (log tail) behind `error`.
    pub fn finish_entry_with(&self, id: &str, state: EntryState, error: Option<&str>, output: Option<&str>, landed_as: Option<&str>) -> Result<bool> {
        let t = now();
        Ok(self.sql.execute(
            "UPDATE queue_entries SET state = ?, error = ?, output = ?, landed_as = COALESCE(?, landed_as), updated_at = ?, finished_at = ? \
             WHERE id = ? AND state NOT IN ('ejected', 'landed')",
            params![state.as_str(), error, output, landed_as, t, t, id],
        )? == 1)
    }

    /// Move an active entry to another lane, keeping its place in time (`seq`, `enqueued_at`).
    pub fn set_entry_lane(&self, change_id: &str, lane: Lane) -> Result<bool> {
        Ok(self.sql.execute(
            "UPDATE queue_entries SET lane = ?, updated_at = ? WHERE change_id = ? AND state NOT IN ('ejected', 'landed')",
            params![lane.as_str(), now(), change_id],
        )? == 1)
    }

    /// Remove a change's active entry (dequeue). Returns it, if there was one.
    pub fn remove_entry(&self, change_id: &str) -> Result<Option<EntryRow>> {
        self.write(|c| {
            let e = c
                .query_row(
                    &format!("SELECT {ENTRY_COLS} FROM queue_entries WHERE change_id = ? AND state NOT IN ('ejected', 'landed')"),
                    [change_id],
                    entry_row,
                )
                .optional()?;
            if let Some(e) = &e {
                c.execute("DELETE FROM queue_entries WHERE id = ?", [&e.id])?;
            }
            Ok(e)
        })
    }

    /// `(landed in the last hour, their average wait in seconds)`.
    pub fn queue_throughput(&self, repo_id: &str) -> Result<(u64, f64)> {
        let since = now() - 3600;
        Ok(self.sql.query_row(
            "SELECT COUNT(*), COALESCE(AVG(finished_at - enqueued_at), 0) FROM queue_entries \
             WHERE repo_id = ? AND state = 'landed' AND finished_at >= ?",
            params![repo_id, since],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, f64>(1)?)),
        )?)
    }

    pub fn repo_queue(&self, repo_id: &str) -> Result<RepoQueue> {
        Ok(self
            .sql
            .query_row("SELECT paused, batch_size, last_green FROM repo_queue WHERE repo_id = ?", [repo_id], |r| {
                Ok(RepoQueue {
                    paused: r.get::<_, i64>(0)? != 0,
                    batch_size: r.get::<_, Option<i64>>(1)?.map(|n| n.max(1) as usize),
                    last_green: r.get(2)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_paused(&self, repo_id: &str, paused: bool) -> Result<()> {
        self.sql.execute(
            "INSERT INTO repo_queue (repo_id, paused, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT (repo_id) DO UPDATE SET paused = excluded.paused, updated_at = excluded.updated_at",
            params![repo_id, paused, now()],
        )?;
        Ok(())
    }

    pub fn set_batch_size(&self, repo_id: &str, size: usize) -> Result<()> {
        self.sql.execute(
            "INSERT INTO repo_queue (repo_id, batch_size, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT (repo_id) DO UPDATE SET batch_size = excluded.batch_size, updated_at = excluded.updated_at",
            params![repo_id, size as i64, now()],
        )?;
        Ok(())
    }

    pub fn set_last_green(&self, repo_id: &str, cs: &str) -> Result<()> {
        self.sql.execute(
            "INSERT INTO repo_queue (repo_id, last_green, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT (repo_id) DO UPDATE SET last_green = excluded.last_green, updated_at = excluded.updated_at",
            params![repo_id, cs, now()],
        )?;
        Ok(())
    }

    // ── audit ──

    pub fn audit(&self, repo_id: &str, actor: &str, action: &str, detail: &Value) -> Result<()> {
        self.sql.execute(
            "INSERT INTO audit (repo_id, at, actor, action, detail) VALUES (?, ?, ?, ?, ?)",
            params![repo_id, now(), actor, action, json(detail)],
        )?;
        Ok(())
    }

    /// Newest first.
    pub fn audit_log(&self, repo_id: &str, limit: usize) -> Result<Vec<Value>> {
        Ok(self.sql.query(
            "SELECT id, at, actor, action, detail FROM audit WHERE repo_id = ? ORDER BY id DESC LIMIT ?",
            params![repo_id, crate::db::limit(limit)],
            |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "at": r.get::<_, i64>(1)?,
                    "actor": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?,
                    "detail": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
                }))
            },
        )?)
    }
}
