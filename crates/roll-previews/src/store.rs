//! The previews database (docs/previews.md, "Data model"). Every read-then-write is one
//! [`Db::write`] closure, so nodes sharing the system database need no leases for it; write
//! closures only touch the database (they may re-run).

use crate::cost::{Cost, HOUR_MS, MONTH_HOURS, Rates};
use crate::settings::Settings;
use crate::{Activity, Desired, Error, Kind, Mode, Preview, Resource, ResourceState, Result, Service, ServiceState, State};
use code_sql::{Conn, Db, OptionalExtension, Target, params};

mod reseal;
mod sign_off;
pub use sign_off::Named;
pub use reseal::Resealed;

/// Every project's stored rules, by what they say ([`Store::enabled_projects`]).
#[derive(Default)]
pub struct EnabledProjects {
    /// Previews are on, with its rules.
    pub enabled: Vec<(String, Settings)>,
    /// Its rules can't be read here ([`Error::RulesUnread`]): neither on nor off.
    pub unread: Vec<String>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (
    project_id TEXT PRIMARY KEY,
    json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS previews (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    repo TEXT NOT NULL,
    change_id TEXT UNIQUE,
    branch TEXT,
    number INTEGER,
    title TEXT NOT NULL,
    github_pr INTEGER,
    head TEXT NOT NULL,
    trusted INTEGER NOT NULL,
    desired TEXT NOT NULL,
    state TEXT NOT NULL,
    error TEXT,
    attempts INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    asleep INTEGER NOT NULL,
    reset_requested TEXT,
    last_reset_at INTEGER,
    last_active_at INTEGER NOT NULL,
    expires_at INTEGER,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS previews_project ON previews (project_id);
-- A pass reads the previews that are due by this (`Store::due_rows`); a settled one's is the
-- largest there is, past every read.
CREATE INDEX IF NOT EXISTS previews_next_at ON previews (next_at);
-- Projects a node that doesn't discover asked the one that does to look at (`Store::want_discovery`).
CREATE TABLE IF NOT EXISTS discover_wanted (
    project_id TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS resources (
    preview_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    parent TEXT NOT NULL,
    mode TEXT NOT NULL,
    ref TEXT,
    state TEXT NOT NULL,
    error TEXT,
    bytes INTEGER NOT NULL,
    usd_month REAL NOT NULL,
    usd_hour REAL NOT NULL,
    spent_usd REAL NOT NULL,
    kept TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, kind, parent)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS resources_ref ON resources (kind, ref);
CREATE TABLE IF NOT EXISTS services (
    preview_id TEXT NOT NULL,
    name TEXT NOT NULL,
    repo TEXT NOT NULL,
    host TEXT NOT NULL UNIQUE,
    url TEXT NOT NULL,
    revision TEXT,
    deployed TEXT,
    state TEXT NOT NULL,
    error TEXT,
    memory_mb INTEGER NOT NULL,
    active_ms INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS run_usage (
    preview_id TEXT NOT NULL,
    month INTEGER NOT NULL,
    gib_ms INTEGER NOT NULL,
    PRIMARY KEY (preview_id, month)
) WITHOUT ROWID;
-- What roll apps billed a preview's service's `pv-` environment, a month's (its builds, compute
-- and egress at roll apps' prices), as last read.
CREATE TABLE IF NOT EXISTS service_spend (
    preview_id TEXT NOT NULL,
    name TEXT NOT NULL,
    month INTEGER NOT NULL,
    usd REAL NOT NULL,
    PRIMARY KEY (preview_id, name, month)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spend (
    project_id TEXT NOT NULL,
    month INTEGER NOT NULL,
    usd REAL NOT NULL,
    PRIMARY KEY (project_id, month)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS shares (
    id TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE,
    expires_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0,
    opened_day INTEGER
) WITHOUT ROWID;
-- Mail about notes still to send (`Engine::tend_tells`): claimed by `next_at`, dropped once sent.
CREATE TABLE IF NOT EXISTS note_tells (
    id TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    review_id TEXT NOT NULL,
    to_handle TEXT NOT NULL,
    subject TEXT NOT NULL,
    text TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL,
    why TEXT NOT NULL DEFAULT 'thread',
    UNIQUE (review_id, to_handle)
);
-- Each person's own settings for previews' mail, by account (`usr_…`): about notes
-- (`notes::NoteMail`), and about their pushes' failed previews (`preview_mail`, on by default).
CREATE TABLE IF NOT EXISTS note_mail_prefs (
    person TEXT PRIMARY KEY,
    mail TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    preview_mail INTEGER NOT NULL DEFAULT 1
);
-- The notes guests left through a share link (their reviews on the change).
CREATE TABLE IF NOT EXISTS guest_notes (
    preview_id TEXT NOT NULL,
    share_id TEXT NOT NULL,
    review_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, review_id)
);
CREATE TABLE IF NOT EXISTS visit_tickets (
    hash TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    roll_session TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    handle TEXT NOT NULL DEFAULT '',
    session_until INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS visit_sessions (
    hash TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    roll_session TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    checked_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS visit_sessions_project ON visit_sessions (project_id);
CREATE TABLE IF NOT EXISTS browser_runs (
    hash TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS visits (
    preview_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    first_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, user_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS gone_pushes (
    host TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    service TEXT NOT NULL,
    revision TEXT NOT NULL,
    at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pinned (
    preview_id TEXT NOT NULL,
    service TEXT NOT NULL,
    revision TEXT NOT NULL,
    host TEXT NOT NULL UNIQUE,
    url TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, service, revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    project_id TEXT NOT NULL,
    preview_id TEXT NOT NULL,
    change_id TEXT,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_at ON events (at);
CREATE TABLE IF NOT EXISTS pinned_data (
    preview_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    kind TEXT NOT NULL,
    parent TEXT NOT NULL,
    name TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, revision, kind, parent)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS dismissed (
    change_id TEXT PRIMARY KEY,
    head TEXT NOT NULL,
    at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS activity (
    preview_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    at INTEGER NOT NULL,
    message TEXT NOT NULL,
    PRIMARY KEY (preview_id, seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS keys (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS screenshots (
    preview_id TEXT PRIMARY KEY,
    head TEXT NOT NULL,
    png TEXT NOT NULL,
    at INTEGER NOT NULL,
    tried TEXT
);
CREATE TABLE IF NOT EXISTS page_shots (
    preview_id TEXT NOT NULL,
    path TEXT NOT NULL,
    head TEXT NOT NULL,
    png TEXT NOT NULL,
    prev_head TEXT,
    prev_png TEXT,
    change_bp INTEGER,
    errors INTEGER NOT NULL DEFAULT 0,
    base_bp INTEGER,
    PRIMARY KEY (preview_id, path)
);
CREATE TABLE IF NOT EXISTS base_history (
    preview_id TEXT NOT NULL,
    head TEXT NOT NULL,
    png TEXT NOT NULL,
    phone_png TEXT,
    pages TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, head)
);
CREATE TABLE IF NOT EXISTS visual_page_accepts (
    preview_id TEXT NOT NULL,
    path TEXT NOT NULL,
    head TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, path)
);
-- A masked base (Neon's anonymized branches): a branch of a data parent masked once by a set
-- of rules (`digest`), which previews masked by those rules branch from instead of masking a copy
-- each. `making` while one converge makes it (until `claim_until`), then `ready`.
CREATE TABLE IF NOT EXISTS mask_bases (
    kind TEXT NOT NULL,
    parent TEXT NOT NULL,
    digest TEXT NOT NULL,
    name TEXT NOT NULL,
    ref TEXT,
    state TEXT NOT NULL,
    made_at INTEGER NOT NULL,
    claim_until INTEGER NOT NULL,
    PRIMARY KEY (kind, parent, name)
);
-- A seeded base (`seed.base`; Neon's and Supabase's seeded parents): the project's seed run once,
-- at the default branch's head, into a branch of each of a preview's data resources (`branches`,
-- JSON [`SeedBranch`]), which previews whose seed inputs match branch from instead of seeding.
-- `digest` is what it was seeded from (the inputs, the masked bases or parents, trust), `lineage`
-- the same without the inputs and masked bases (a newer one of a lineage replaces it), `inputs`
-- the seed's inputs' digest alone. `making` while one converge makes it (until `claim_until`),
-- then `ready`; `bytes` and `usd_month` what its branches hold, read again by the leader.
CREATE TABLE IF NOT EXISTS seed_bases (
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    digest TEXT NOT NULL,
    lineage TEXT NOT NULL,
    repo TEXT NOT NULL,
    inputs TEXT NOT NULL,
    branches TEXT NOT NULL,
    state TEXT NOT NULL,
    made_at INTEGER NOT NULL,
    claim_until INTEGER NOT NULL,
    bytes INTEGER NOT NULL DEFAULT 0,
    usd_month REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (project_id, name)
);
-- A page someone refused at a head (Chromatic's Deny), with why: the review fails until a new
-- head or an accept; an accept of the page clears it, as a refusal clears the page's accept.
CREATE TABLE IF NOT EXISTS visual_page_refusals (
    preview_id TEXT NOT NULL,
    path TEXT NOT NULL,
    head TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    reason TEXT NOT NULL,
    PRIMARY KEY (preview_id, path)
);
-- A note made a work item on its change's repo (`POST …/notes/{note}/work`): once a note.
CREATE TABLE IF NOT EXISTS note_work (
    preview_id TEXT NOT NULL,
    review_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    url TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, review_id)
);
-- A note's assignee and priority (`PUT …/notes/{note}/assignment`): the assignee an account
-- (`usr_…`), read back only while their own role opens the project's previews.
CREATE TABLE IF NOT EXISTS note_assign (
    preview_id TEXT NOT NULL,
    review_id TEXT NOT NULL,
    assignee TEXT,
    priority TEXT,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, review_id)
);
-- Who a change's preview asks to sign off (docs/previews.md, a sign-off from the people you
-- name), as its head `head` was read: one row a named handle. `state`: `asked` (`account`,
-- a `usr_…` whose own role opened the project's previews then), `author` (the change's own: never
-- asked), `gone` (no member whose role opens them). `signed_at`: when they signed off at `head`.
-- Rows of an earlier head count for nothing, and go when the next head is asked.
CREATE TABLE IF NOT EXISTS sign_offs (
    preview_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    head TEXT NOT NULL,
    account TEXT,
    state TEXT NOT NULL,
    signed_at INTEGER,
    PRIMARY KEY (preview_id, handle)
);
-- The people a change adds to its project's (`@roll preview sign-off @a`), by handle.
CREATE TABLE IF NOT EXISTS sign_off_named (
    preview_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, handle)
);
CREATE TABLE IF NOT EXISTS resolved_notes (
    preview_id TEXT NOT NULL,
    review_id TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, review_id)
);
CREATE TABLE IF NOT EXISTS mail (
    id TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    sender TEXT NOT NULL,
    recipients TEXT NOT NULL,
    subject TEXT,
    size INTEGER NOT NULL,
    raw TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS mail_by_preview ON mail (preview_id, at);
CREATE TABLE IF NOT EXISTS replay_writes (
    id TEXT PRIMARY KEY,
    preview_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    service TEXT NOT NULL,
    size INTEGER NOT NULL,
    sealed TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS replay_writes_by_preview ON replay_writes (preview_id, at);
CREATE TABLE IF NOT EXISTS budget_alerts (
    project_id TEXT NOT NULL,
    month INTEGER NOT NULL,
    max_usd REAL NOT NULL,
    level INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project_id, month, max_usd, level)
);
CREATE TABLE IF NOT EXISTS budget_sleeps (
    project_id TEXT NOT NULL,
    month INTEGER NOT NULL,
    max_usd REAL NOT NULL,
    at INTEGER NOT NULL,
    lifted_at INTEGER,
    told INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_id, month)
);
CREATE TABLE IF NOT EXISTS masking_notices (
    project_id TEXT NOT NULL,
    resource TEXT NOT NULL,
    col TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project_id, resource, col)
);
CREATE TABLE IF NOT EXISTS hooks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    branches TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    fired_at INTEGER,
    created_by TEXT,
    maker TEXT
);

-- A project's flows (docs/previews.md, Flows): steps
-- derived from a team member's session replay (`recorded`, what an edit is held to; `steps`, as
-- edited), replayed in every screenshot run. `source`: the preview and session or note it came
-- from; `version`: raised by each change; `last_run`: its latest run's checkpoints.
CREATE TABLE IF NOT EXISTS flows (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    page TEXT NOT NULL,
    steps TEXT NOT NULL,
    recorded TEXT NOT NULL,
    source TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    changed_by TEXT,
    changed_at INTEGER,
    version INTEGER NOT NULL,
    last_run TEXT,
    UNIQUE (project_id, name)
);
-- Every make, change and delete of a project's flows: who, when, which version.
CREATE TABLE IF NOT EXISTS flow_log (
    project_id TEXT NOT NULL,
    flow_id TEXT NOT NULL,
    name TEXT NOT NULL,
    what TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    version INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS flow_log_project ON flow_log (project_id, at);
-- A failed flow's run's recording (docs/previews.md, A failed flow's run as a replay): its last
-- run's (`flows.last_run`, at `run_at` on `preview_id`), sealed as a session's and bound to the
-- project, the flow and that run; replaced or gone with that run, and counted with the project's
-- sessions' bytes (`recording::PROJECT_SESSION_BYTES`).
CREATE TABLE IF NOT EXISTS flow_recordings (
    project_id TEXT NOT NULL,
    flow_id TEXT NOT NULL,
    preview_id TEXT NOT NULL,
    run_at INTEGER NOT NULL,
    size INTEGER NOT NULL,
    stored INTEGER NOT NULL,
    sealed TEXT NOT NULL,
    PRIMARY KEY (project_id, flow_id)
);
-- What a flow's page ran on main's preview, per revision of its service it ran at
-- (docs/previews.md, Flows picked by what a change's code reaches): the files its scripts'
-- source maps name (`json`, a `coverage::Covered`), of the flow's steps as replayed (`steps`, a
-- digest). The newest `coverage::HEADS_KEPT` revisions a flow, `coverage::PROJECT_BYTES` a project.
CREATE TABLE IF NOT EXISTS flow_coverage (
    project_id TEXT NOT NULL,
    flow TEXT NOT NULL,
    revision TEXT NOT NULL,
    service TEXT NOT NULL,
    steps TEXT NOT NULL,
    json TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project_id, flow, revision)
);

CREATE TABLE IF NOT EXISTS project_domains (
    project_id TEXT PRIMARY KEY,
    base TEXT NOT NULL UNIQUE,
    https INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS git_skips (
    project_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    branch TEXT NOT NULL,
    PRIMARY KEY (project_id, repo, branch)
);
CREATE TABLE IF NOT EXISTS bypass (
    project_id TEXT PRIMARY KEY,
    hash TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT,
    maker TEXT,
    maker_checked INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS runtime_facts (
    preview_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    json TEXT NOT NULL,
    PRIMARY KEY (preview_id, kind)
);
CREATE TABLE IF NOT EXISTS rules_makers (
    project_id TEXT PRIMARY KEY,
    by TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS env_refs (
    project_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    name TEXT NOT NULL,
    reference TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project_id, scope, name)
);
CREATE TABLE IF NOT EXISTS git_reports (
    preview_id TEXT PRIMARY KEY,
    status TEXT,
    comment_id INTEGER,
    comment_hash TEXT
);
CREATE TABLE IF NOT EXISTS pull_comments (
    service TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    comment_id INTEGER NOT NULL,
    PRIMARY KEY (service, repo, number)
);
CREATE TABLE IF NOT EXISTS git_pulls (
    preview_id TEXT PRIMARY KEY,
    number INTEGER NOT NULL,
    url TEXT NOT NULL,
    fork INTEGER NOT NULL,
    approved_head TEXT,
    approved_by TEXT
);
CREATE TABLE IF NOT EXISTS note_crops (
    preview_id TEXT NOT NULL,
    note_id TEXT NOT NULL,
    png TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, note_id)
);
-- Pictures reviewers took of their own tab, from the page (`POST /__roll/screen`), until their
-- note claims one (`owner`: `team`, or `share:<id>` for a share link's guest).
CREATE TABLE IF NOT EXISTS own_screens (
    preview_id TEXT NOT NULL,
    token TEXT NOT NULL,
    owner TEXT NOT NULL,
    image TEXT NOT NULL,
    mime TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, token)
);
-- A note's reviewer's own requests through roll (`POST /__roll/requests`): kept under a token
-- until their note claims them (`note_id` empty; `owner`: `team`, or `share:<id>` for a share
-- link's guest), then that note's. Their paths are kept masked.
CREATE TABLE IF NOT EXISTS note_requests (
    preview_id TEXT NOT NULL,
    token TEXT NOT NULL,
    owner TEXT NOT NULL,
    lines TEXT NOT NULL,
    at INTEGER NOT NULL,
    note_id TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (preview_id, token)
);
-- A note's session replay (`POST /__roll/recording`): what its reviewer's page looked like and
-- what they did on it before the note, cleaned (`recording::clean`), packed and sealed. Kept
-- under a token until their note claims it (`note_id` empty; `owner`: `team`, or `share:<id>`
-- for a share link's guest), then that note's, until the note is resolved or the preview goes.
CREATE TABLE IF NOT EXISTS note_recordings (
    preview_id TEXT NOT NULL,
    token TEXT NOT NULL,
    owner TEXT NOT NULL,
    service TEXT NOT NULL,
    size INTEGER NOT NULL,
    sealed TEXT NOT NULL,
    at INTEGER NOT NULL,
    note_id TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (preview_id, token)
);
-- A team visitor's session replay kept without a note (`POST /__roll/session`, the project's
-- `sessions` rule): cleaned as a note's (`recording::clean`), packed and sealed, bound to its
-- preview and row. `why`: what the page said went wrong (`error,request,rage`; empty: a sample).
-- `stored`: the sealed bytes (with `log`'s), counted against the project's cap. `log`: what its
-- timeline holds as its list says, searches and filters it (`recording::LogSummary`), sealed; `''`
-- for one kept before. `errors` and `top_status`: how many errors its page had and the highest
-- status its requests were answered (0 before), so a filter on them narrows the rows read before
-- any summary is opened. Gone with the preview, past the project's `days`, or when the rule is
-- turned off.
CREATE TABLE IF NOT EXISTS sessions (
    preview_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    service TEXT NOT NULL,
    path TEXT NOT NULL,
    why TEXT NOT NULL,
    ms INTEGER NOT NULL,
    size INTEGER NOT NULL,
    stored INTEGER NOT NULL,
    sealed TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, id)
);
CREATE INDEX IF NOT EXISTS sessions_project ON sessions (project_id, at);
-- A project's saved filters of its kept sessions (docs/previews.md, Saved filters): a name, once
-- a project, and the filter's own fields (`filter`, JSON as the list's address gives them: never a
-- session's data). `made_by`: who made it. Gone with the project's settings.
CREATE TABLE IF NOT EXISTS session_filters (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    filter TEXT NOT NULL,
    made_by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, name)
);
-- A replay's pictures and fonts (docs/previews.md, Its pictures and fonts, from roll): what the
-- preview's service answered for the ones a kept recording lists, read when it was kept, once a
-- preview whatever how many recordings show it. `digest`: HMAC-SHA-256 of its bytes under the
-- preview's key (`replay_asset_keys`), so the digest says nothing of a picture to whoever reads
-- only this database. `kind`: its type, as its bytes are. `size` its bytes, `stored` its sealed
-- bytes (what's counted). Sealed with the deployment key, bound to (preview, digest). Gone in
-- the write that drops the last recording using it (`replay_asset_uses`), and with the preview.
CREATE TABLE IF NOT EXISTS replay_assets (
    preview_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    kind TEXT NOT NULL,
    size INTEGER NOT NULL,
    stored INTEGER NOT NULL,
    sealed TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, digest)
);
-- Which recording shows which: `rec` a note's recording's token (`rrc_…`) or a kept session's id
-- (`pvs_…`), `slot` its place in the recording's lists (`p3`: `pictures[3]`, `f0`: `fonts[0]`).
CREATE TABLE IF NOT EXISTS replay_asset_uses (
    preview_id TEXT NOT NULL,
    rec TEXT NOT NULL,
    slot TEXT NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY (preview_id, rec, slot)
);
CREATE INDEX IF NOT EXISTS replay_asset_uses_digest ON replay_asset_uses (preview_id, digest);
-- Why one a recording lists wasn't kept, where roll tried and said (a photo past 1 MiB it couldn't
-- shrink under it, another site's font it couldn't fetch): what its route's 404 says. Gone with
-- the recording, as its uses are.
CREATE TABLE IF NOT EXISTS replay_asset_skips (
    preview_id TEXT NOT NULL,
    rec TEXT NOT NULL,
    slot TEXT NOT NULL,
    why TEXT NOT NULL,
    PRIMARY KEY (preview_id, rec, slot)
);
-- A preview's key for its replay assets' digests (32 random bytes, base64), sealed.
CREATE TABLE IF NOT EXISTS replay_asset_keys (
    preview_id TEXT NOT NULL PRIMARY KEY,
    sealed TEXT NOT NULL
);
-- A note or a reply on a preview of no change (a branch's, main's, a Git URL service's): the
-- preview's own, in the shape of a change's comment review (`notes::thread` reads both), gone with
-- the preview. `outside`: a share link's guest's, or a fork's preview's page's words.
CREATE TABLE IF NOT EXISTS own_notes (
    preview_id TEXT NOT NULL,
    id TEXT NOT NULL,
    by TEXT NOT NULL,
    body TEXT NOT NULL,
    at INTEGER NOT NULL,
    outside INTEGER NOT NULL,
    PRIMARY KEY (preview_id, id)
);
-- Who last pushed a branch in roll code, as its `push` events said (a new note on the branch's or
-- main's preview tells them): one row a branch, gone after `PUSHERS_KEEP_MS` without a push.
CREATE TABLE IF NOT EXISTS branch_pushers (
    repo TEXT NOT NULL,
    branch TEXT NOT NULL,
    pusher TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo, branch)
);
CREATE INDEX IF NOT EXISTS branch_pushers_at ON branch_pushers (at);
-- A note's draft from a team reviewer's page (`POST /__roll/draft`): what they wrote and where,
-- sealed, kept under a token for roll's window to read and post. The note it became claims it
-- (`note_id`), which empties `sealed`: the row then only says it was posted, until it ends.
-- What a preview's pages sent roll to keep for a note (`/__roll/screen`, `/__roll/recording`,
-- `/__roll/requests`, `/__roll/draft`), each counted against who sent it (`counted`: `share:<id>`
-- for a share link's guests, all of them; `visit:<hash>` for one visit of the team's): at most
-- `notes::UPLOADS_PER_HOUR` an hour each, taken before it's read.
CREATE TABLE IF NOT EXISTS page_uploads (
    preview_id TEXT NOT NULL,
    counted TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS page_uploads_counted ON page_uploads (preview_id, counted, at);
-- Where the reseal after a deployment-key rotation is, one row per current key (`reseal.rs`).
CREATE TABLE IF NOT EXISTS reseal_cursors (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS note_drafts (
    preview_id TEXT NOT NULL,
    token TEXT NOT NULL,
    sealed TEXT NOT NULL,
    at INTEGER NOT NULL,
    note_id TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (preview_id, token)
);
CREATE TABLE IF NOT EXISTS leases (
    preview_id TEXT NOT NULL,
    service TEXT NOT NULL,
    lease TEXT NOT NULL,
    issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (preview_id, lease)
);
CREATE TABLE IF NOT EXISTS restore_points (
    preview_id TEXT NOT NULL,
    point TEXT NOT NULL,
    label TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    parent TEXT NOT NULL,
    name TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT,
    source TEXT NOT NULL,
    mask TEXT NOT NULL,
    PRIMARY KEY (preview_id, point, kind, parent)
);
CREATE TABLE IF NOT EXISTS kept_output (
    preview_id TEXT NOT NULL,
    head TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    what TEXT NOT NULL,
    at INTEGER NOT NULL,
    ok INTEGER NOT NULL,
    cut INTEGER NOT NULL,
    text TEXT NOT NULL,
    PRIMARY KEY (preview_id, head, attempt, what)
);
";

/// A page against the baseline's at its path: how much differs (basis points), the change's
/// signature, and why it wasn't compared when it wasn't.
type PageAgainstBase = (String, Option<i64>, Option<String>, Option<&'static str>);

/// [`Store::set_page_shots`]'s rows, prepared: path, PNG, errors, the one before, change, report.
type PageShotRow = (String, String, i64, Option<(String, String)>, Option<i64>, Option<String>);

fn write_page_shots(c: &Conn<'_>, id: &str, head: &str, rows: &[PageShotRow], wanted: &[String]) -> Result<()> {
    upsert_page_shots(c, id, head, rows)?;
    let paths: Vec<String> = c.query("SELECT path FROM page_shots WHERE preview_id = ?", [id], |r| r.get(0))?;
    for gone in paths.iter().filter(|p| !wanted.contains(p)) {
        // The team's own snapshots at this head stay (sent from their tests, not taken by this
        // run); an earlier head's go.
        c.execute("DELETE FROM page_shots WHERE preview_id = ? AND path = ? AND NOT (path LIKE 'snap:%' AND head = ?)", [id, gone.as_str(), head])?;
    }
    Ok(())
}

fn upsert_page_shots(c: &Conn<'_>, id: &str, head: &str, rows: &[PageShotRow]) -> Result<()> {
    for (path, png, errors, before, change_bp, report) in rows {
        match before {
            Some((prev_head, prev_png)) => c.execute(
                "INSERT INTO page_shots (preview_id, path, head, png, prev_head, prev_png, change_bp, errors, report) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, path) DO UPDATE SET head = excluded.head, png = excluded.png, prev_head = excluded.prev_head, prev_png = excluded.prev_png, \
                 change_bp = excluded.change_bp, errors = excluded.errors, base_bp = NULL, base_sig = NULL, base_none = NULL, report = excluded.report, against = NULL",
                params![id, path, head, png, prev_head, prev_png, change_bp, errors, report],
            )?,
            None => c.execute(
                "INSERT INTO page_shots (preview_id, path, head, png, errors, report) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, path) DO UPDATE SET head = excluded.head, png = excluded.png, errors = excluded.errors, base_bp = NULL, base_sig = NULL, base_none = NULL, report = excluded.report, against = NULL",
                params![id, path, head, png, errors, report],
            )?,
        };
    }
    Ok(())
}

type ReportCols<'a> = (&'a Option<String>, &'a Option<String>, Option<&'a str>, &'a Option<String>, &'a Option<String>);

fn write_page_report(c: &Conn<'_>, id: &str, (health, a11y, text, links, api): ReportCols<'_>) -> Result<()> {
    c.execute("UPDATE screenshots SET health = ?, a11y = ?, text = ?, links = ?, api = ? WHERE preview_id = ?", params![health, a11y, text, links, api, id])?;
    Ok(())
}

/// [`Store::set_screenshot`]'s row, prepared.
struct ScreenshotRow {
    b64: String,
    now: i64,
    phone_b64: Option<String>,
    speed: Option<String>,
    before: Option<(String, String, Option<String>, Option<String>)>,
    change_bp: Option<i64>,
    phone_change_bp: Option<i64>,
}

fn write_screenshot(c: &Conn<'_>, id: &str, head: &str, row: &ScreenshotRow) -> Result<()> {
    let ScreenshotRow { b64, now, phone_b64, speed, before, change_bp, phone_change_bp } = row;
    let now = *now;
    match &before {
        Some((prev_head, prev_png, prev_speed, prev_phone)) => c.execute(
            "INSERT INTO screenshots (preview_id, head, png, at, tried, prev_head, prev_png, change_bp, speed, prev_speed, phone_png, prev_phone_png, phone_change_bp) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (preview_id) DO UPDATE SET head = excluded.head, png = excluded.png, at = excluded.at, tried = excluded.tried, \
             prev_head = excluded.prev_head, prev_png = excluded.prev_png, change_bp = excluded.change_bp, speed = excluded.speed, prev_speed = excluded.prev_speed, \
             phone_png = excluded.phone_png, prev_phone_png = excluded.prev_phone_png, phone_change_bp = excluded.phone_change_bp",
            params![id, head, b64, now, head, prev_head, prev_png, change_bp, speed, prev_speed, phone_b64, prev_phone, phone_change_bp],
        )?,
        // A first one, or the same head again: what came before stays.
        None => c.execute(
            "INSERT INTO screenshots (preview_id, head, png, at, tried, speed, phone_png) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (preview_id) DO UPDATE SET head = excluded.head, png = excluded.png, at = excluded.at, tried = excluded.tried, speed = excluded.speed, \
             phone_png = excluded.phone_png",
            params![id, head, b64, now, head, speed, phone_b64],
        )?,
    };
    Ok(())
}

/// How long a screenshot link (in a pull request comment) works after the screenshot was taken.
pub const SCREENSHOT_LINK_MS: i64 = 30 * 24 * 3_600_000;

/// A note's id (its review's) as links carry it.
pub fn note_id_ok(note: &str) -> bool {
    !note.is_empty() && note.len() <= 64 && note.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The most notes and replies a preview of no change keeps ([`Store::add_own_note`]).
pub const OWN_NOTES_MAX: i64 = 5000;

/// The largest crop of a note's element kept (a PNG).
pub const CROP_MAX: usize = 512 << 10;
/// The most crops kept per preview.
pub const CROPS_KEPT: usize = 50;
/// The most notes cropped in one screenshot run.
pub const CROPS_PER_RUN: usize = 10;
/// How long a reviewer's own picture waits for its note (`POST /__roll/screen`).
pub const SCREEN_WAITS_MS: i64 = 30 * 60_000;
/// The most pictures waiting for their notes, per preview and owner (the team, or one share
/// link's guests): the oldest go.
pub const SCREENS_WAITING: usize = 20;

/// The most notes whose own requests through roll are kept, per preview: the oldest go.
pub const NOTE_REQUESTS_KEPT: usize = 500;

/// How a note's picture was taken, as the notes list says it: roll's crop's viewport and steps
/// when as its reviewer saw it, and whose it is when its reviewer took it (`team`, `guest`).
pub type Cropped = (Option<String>, Option<String>);

/// A note's picture: roll's crop of its element, or one its reviewer took of their own tab.
#[derive(Clone, Debug, PartialEq)]
pub struct Crop {
    pub image: Vec<u8>,
    /// `image/png`, `image/jpeg` or `image/webp`.
    pub mime: String,
    /// How roll's crop was taken, when as its reviewer saw it.
    pub seen: Option<String>,
    /// Taken by its reviewer: `team`, or `guest` (a share link's, outside the team).
    pub own: Option<String>,
}

/// The newest activity lines kept per preview.
pub const ACTIVITY_KEEP: i64 = 200;
/// The longest slug: leaves room for a service name in a 63-character host label.
pub const SLUG_MAX: usize = 40;

/// Who may open a preview's services (`runtime`'s gate).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    /// The link's token (it lets people in only under `access: link`).
    pub token: String,
    /// The project's rule.
    pub mode: crate::settings::Access,
    /// The project's bypass secret's SHA-256 (hex), for automation (`x-roll-preview-bypass`);
    /// never for a fork's (`trusted: false`) preview.
    pub bypass: Option<String>,
    /// The preview's project (whose bypass secret and rule these are).
    pub project: String,
    /// Who made the bypass secret (`usr_…`), whose rights it works at; none for the operator's
    /// (and one from before makers were kept).
    pub bypass_maker: Option<String>,
    /// When its maker was last asked whether they still may.
    pub bypass_checked: i64,
}

impl Access {
    /// Whether anything at all is needed to open it (not `public`).
    pub fn required(&self) -> bool {
        self.mode != crate::settings::Access::Public
    }

    /// The link's token, while it lets people in (`access: link`).
    pub fn link_token(&self) -> Option<&str> {
        (self.mode == crate::settings::Access::Link && !self.token.is_empty()).then_some(self.token.as_str())
    }
}

/// The most deploy hooks a project has.
pub const MAX_HOOKS: i64 = 20;

/// A project's deploy hook (Vercel's and Netlify's): a secret URL that rebuilds its previews of
/// `branches` at their heads, for a headless CMS's publish webhook.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Hook {
    pub id: String,
    pub project: String,
    pub name: String,
    pub branches: Vec<String>,
    pub created_at: i64,
    /// When it last rebuilt anything.
    pub fired_at: Option<i64>,
    /// Who made it, by their handle (`operator`: the operator, and every hook from before
    /// makers were kept).
    pub made_by: String,
    /// The person (`usr_…`) it works at the rights of; none for the operator's.
    #[serde(skip)]
    pub maker: Option<String>,
}

/// A hook's columns, as [`hook_row`] reads them.
const FLOW_COLUMNS: &str = "id, name, page, steps, recorded, source, by, at, changed_by, changed_at, version, last_run, \
     (SELECT COUNT(*) FROM flow_recordings r WHERE r.project_id = flows.project_id AND r.flow_id = flows.id)";

fn json_of<T: serde::Serialize + ?Sized>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| Error::Internal(e.to_string()))
}

fn flow_row(r: &code_sql::Row<'_>) -> code_sql::Result<crate::flows::Flow> {
    fn read<T: serde::de::DeserializeOwned>(s: String) -> code_sql::Result<T> {
        serde_json::from_str(&s).map_err(|e| code_sql::Error::Conversion(e.to_string()))
    }
    let json = |i: usize| -> code_sql::Result<String> { r.get(i) };
    let steps: Vec<crate::flows::FlowStep> = read(json(3)?)?;
    let to_give = steps.iter().filter(|s| matches!(s, crate::flows::FlowStep::Type(_, None))).count();
    Ok(crate::flows::Flow {
        id: r.get(0)?,
        name: r.get(1)?,
        page: r.get(2)?,
        steps,
        recorded: read(json(4)?)?,
        from: read(json(5)?)?,
        by: r.get(6)?,
        at: r.get(7)?,
        changed_by: r.get(8)?,
        changed_at: r.get(9)?,
        version: r.get(10)?,
        to_give,
        // Whether its run's recording is still kept (the project's bytes may have let it go).
        last_run: r.get::<_, Option<String>>(11)?.and_then(|s| serde_json::from_str::<crate::flows::LastRun>(&s).ok()).map(|run| crate::flows::LastRun { recording: r.get::<_, i64>(12).is_ok_and(|n| n > 0), ..run }),
    })
}

const HOOK_COLUMNS: &str = "id, project_id, name, branches, created_at, fired_at, created_by, maker";

fn hook_row(r: &code_sql::Row<'_>) -> code_sql::Result<Hook> {
    let globs: String = r.get(3)?;
    let made_by = r.get::<_, Option<String>>(6)?.unwrap_or_else(|| OPERATOR.into());
    Ok(Hook { id: r.get(0)?, project: r.get(1)?, name: r.get(2)?, branches: serde_json::from_str(&globs).unwrap_or_default(), created_at: r.get(4)?, fired_at: r.get(5)?, made_by, maker: r.get(7)? })
}

/// Who made what nobody signed in made (and what was made before makers were kept).
pub const OPERATOR: &str = "operator";

/// A project's bypass secret, without the secret ([`Store::bypass_made`]).
#[derive(Clone, Debug)]
pub struct BypassMade {
    pub created_at: i64,
    /// Who made it, by their handle ([`OPERATOR`]: the operator, and one from before makers
    /// were kept).
    pub made_by: String,
}

/// How many people [`Store::visitors`] names.
pub const VISITORS: usize = 8;

/// Mail about a note still to send ([`Store::claim_tells`]).
#[derive(Clone, Debug)]
pub struct Tell {
    pub id: String,
    pub preview: String,
    /// Their roll handle; their account (`usr_…`) for a failed preview's and an assigned note's
    /// ([`crate::notes::Why::by_account`]).
    pub to: String,
    pub subject: String,
    pub text: String,
    pub attempts: i64,
    pub why: crate::notes::Why,
}

/// A note's assignee (an account, `usr_…`) and priority, as kept ([`Store::assign_note`]).
pub type Assigned = (Option<String>, Option<crate::notes::Priority>);

/// A live share link, as [`Store::share_live`] finds it.
#[derive(Clone, Debug)]
pub struct LiveShare {
    pub id: String,
    pub ends: i64,
    pub label: String,
    /// Its visitors may leave notes.
    pub notes: bool,
    /// Who made it (`usr_…`: a person, or the person behind their token); none for the operator.
    pub maker: Option<String>,
    /// When its maker was last asked whether they still may.
    pub maker_checked: i64,
}

/// The SHA-256 (hex) a bypass secret is kept as.
pub fn bypass_hash(secret: &str) -> String {
    use roll_crypto::sha2::Digest;
    hex::encode(roll_crypto::sha2::Sha256::digest(secret.as_bytes()))
}

/// The longest a browser run's key is good for ([`Store::browser_key`]): a run's own time and
/// its task's start.
pub const BROWSER_KEY_MS: i64 = 30 * 60_000;

/// The longest a check's key for its preview is good for ([`Store::check_key`]): `roll.toml`'s
/// longest `timeout` (an hour), preparing its container and a minute.
pub const CHECK_KEY_MS: i64 = 72 * 60_000;

/// A run's key in its parts (`rpb_<r|w|c><until>_<nonce>_<mac>`): what it may do (a browser
/// run's reads, or its writes too; `c`: a `roll.toml` check's), when it ends, its run's nonce
/// and its MAC.
fn browser_key_parts(key: &str) -> Option<(char, i64, &str, &str)> {
    let mut parts = key.strip_prefix("rpb_")?.split('_');
    let (head, nonce, mac) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut c = head.chars();
    let scope = c.next().filter(|s| matches!(s, 'r' | 'w' | 'c'))?;
    Some((scope, c.as_str().parse::<i64>().ok()?, nonce, mac))
}

/// A signed-in visitor's session ([`Store::visit_session`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisitSession {
    pub user: String,
    /// The roll session (`ses_…`) that got its ticket: the visit lasts no longer than it does.
    pub roll_session: String,
    pub project: String,
    pub expires_at: i64,
    pub checked_at: i64,
}

/// Which preview a branched resource belongs to (for scoped tokens: feature/roll-mcp).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Environment {
    pub preview_id: String,
    pub project_id: String,
}

/// A preview as the engine works on it: the row, without its lists.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub project_id: String,
    pub slug: String,
    pub repo: String,
    pub change_id: Option<String>,
    pub branch: Option<String>,
    pub number: Option<i64>,
    pub title: String,
    pub github_pr: Option<i64>,
    pub head: String,
    pub trusted: bool,
    pub desired: Desired,
    pub state: State,
    pub error: Option<String>,
    pub attempts: i64,
    pub next_at: i64,
    pub asleep: bool,
    /// Resources to re-branch (`"<kind>:<parent>"`), or `["*"]` for all.
    pub reset_requested: Option<Vec<String>>,
    pub last_reset_at: Option<i64>,
    pub last_active_at: i64,
    pub expires_at: Option<i64>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Bumped by every write that asks for a converge (`next_at = 0`): a converge settles a
    /// row only if nothing asked for another one meanwhile.
    pub generation: i64,
    /// The change's earlier head its own repo's services keep running, because every push since
    /// touched only paths the path filters ignore (`None`: they run `head`).
    pub runs: Option<String>,
    /// When its project is discovered next whatever is heard of it (ms): the start of its warning,
    /// then its TTL's end ([`Store::discover_due`]). `None`: only what's heard, and the sweep.
    pub discover_at: Option<i64>,
}

impl Row {
    /// The head the change's own repo's services, release, seed, schema and screenshot are of.
    pub fn build(&self) -> &str {
        self.runs.as_deref().unwrap_or(&self.head)
    }

    /// The default branch's preview roll keeps to compare changes with (`checks.baseline`).
    pub fn is_baseline(&self) -> bool {
        self.change_id.is_none() && self.created_by == BASELINE_BY
    }
}

/// A preview's screenshot row without its PNGs ([`Store::shot_facts`]).
#[derive(Default)]
struct ShotFacts {
    /// When it was taken (none: no screenshot).
    at: Option<i64>,
    head: Option<String>,
    prev_head: Option<String>,
    change_bp: Option<i64>,
    phone_change_bp: Option<i64>,
    has_phone: bool,
    speed: Option<crate::PageSpeed>,
    prev_speed: Option<crate::PageSpeed>,
    health: Option<crate::PageHealth>,
    a11y: Option<crate::PageA11y>,
    links: Option<crate::PageLinks>,
    base: Option<BaseRow>,
}

/// The most caught mail a preview keeps, in bytes (its messages as sent).
pub const MAIL_BYTES: i64 = 10 << 20;

/// The largest body a kept write has ([`Store::keep_write`]); a larger one isn't kept.
pub const WRITE_BODY_MAX: usize = 64 << 10;
/// How many writes a preview keeps, and their bodies' bytes in all (the oldest go first).
const WRITES_KEPT: i64 = 20;
/// The most of one start's or job's output kept (its end: where it failed).
pub const KEPT_OUTPUT_BYTES: usize = 1 << 20;
/// The heads a preview keeps its starts' and jobs' output for (the newest).
pub const KEPT_HEADS: usize = 3;
/// The attempts a head keeps them for (the newest).
pub const KEPT_ATTEMPTS: usize = 5;
const WRITES_BYTES: i64 = 256 << 10;

/// A write a trusted preview's service took (`replay_writes`), as it's replayed: never its other
/// headers (a visitor's cookies are their credentials), never the query.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct KeptWrite {
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub service: String,
    pub method: String,
    pub path: String,
    pub content_type: Option<String>,
    /// Base64 of the body.
    pub body: String,
}

/// How many of a baseline's heads keep their screenshots (to compare changes at their merge base).
pub const BASE_HISTORY: usize = 10;

/// A preview's screenshots, base64 as stored: desktop, phone, and its other pages by path.
/// A preview's schema changes (`None`: not known), their risks, and its release's last run.
type ReleaseFacts = (Option<Vec<String>>, Vec<String>, Option<crate::ReleaseRun>);

struct Shots {
    head: String,
    png: String,
    phone: Option<String>,
    pages: std::collections::BTreeMap<String, String>,
    /// How the page loaded and what it missed, as stored (`PageSpeed`, `PageA11y` JSON).
    speed: Option<String>,
    a11y: Option<String>,
    health: Option<String>,
    /// The first page's visible text.
    text: Option<String>,
    /// Its broken links (`PageLinks` JSON).
    links: Option<String>,
    /// The first service's API operations, a line each.
    api: Option<String>,
    /// The other pages' reports by path (`PageReport` JSON).
    page_reports: std::collections::BTreeMap<String, String>,
}

/// Who made a baseline (`created_by`).
pub const BASELINE_BY: &str = "roll";

/// What a new preview is made from.
#[derive(Clone, Debug)]
pub struct New {
    pub project_id: String,
    /// The slug's first part: `pr482`, `c17`, a branch name.
    pub key: String,
    pub project_name: String,
    pub repo: String,
    pub change_id: Option<String>,
    pub branch: Option<String>,
    pub number: Option<i64>,
    pub title: String,
    pub github_pr: Option<i64>,
    pub head: String,
    pub trusted: bool,
    pub state: State,
    pub expires_at: Option<i64>,
    pub created_by: String,
}

/// An earlier push's own data: a copy-on-write branch of the preview's branch of `parent`, taken
/// as the next head's data step began, so `revision`'s code runs on the data it left.
#[derive(Clone, PartialEq)]
pub struct PinnedData {
    pub revision: String,
    pub kind: Kind,
    pub parent: String,
    /// Its name in the product (the guard its delete checks).
    pub name: String,
    pub r#ref: String,
    pub kept: Option<String>,
    /// The preview's branch it was copied from.
    pub source: String,
}

/// `kept` holds credentials: never printed.
impl std::fmt::Debug for PinnedData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedData")
            .field("revision", &self.revision)
            .field("kind", &self.kind)
            .field("parent", &self.parent)
            .field("name", &self.name)
            .field("ref", &self.r#ref)
            .field("kept", &self.kept.as_ref().map(|_| "<redacted>"))
            .field("source", &self.source)
            .finish()
    }
}

/// What [`Store::claim_mask_base`] found.
#[derive(Clone, Debug, PartialEq)]
pub enum BaseClaim {
    /// Branch from this one.
    Ready { name: String, r#ref: String },
    /// Make one named so (and say [`Store::mask_base_ready`]).
    Make { name: String },
    /// Another converge is making one: mask this branch itself meanwhile.
    Busy,
}

/// One data resource's branch in a seeded base: what it was made from (`from`, a masked base's
/// ref; empty: the parent itself) and its ref (empty until it's made).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SeedBranch {
    pub kind: Kind,
    pub parent: String,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub r#ref: String,
}

/// What [`Store::claim_seed_base`] found.
#[derive(Clone, Debug, PartialEq)]
pub enum SeedClaim {
    /// Branch each resource from its branch here.
    Ready { name: String, branches: Vec<SeedBranch> },
    /// Make one named so (and say [`Store::seed_base_ready`]).
    Make { name: String },
    /// Another converge is making it.
    Busy,
}

/// A seeded base's row, as the leader's sweep reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct SeedBaseRow {
    pub project_id: String,
    pub name: String,
    pub lineage: String,
    pub repo: String,
    pub inputs: String,
    pub branches: Vec<SeedBranch>,
    pub ready: bool,
    pub made_at: i64,
    pub claim_until: i64,
}

/// A restore point (`…/restore-points`): the preview's data saved as it was, to put back later.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct RestorePoint {
    pub id: String,
    pub label: String,
    pub by: String,
    pub at: i64,
    /// What it holds, `<kind>:<parent>`.
    pub data: Vec<String>,
}

/// One branch a restore point holds: a copy-on-write branch of the preview's branch of
/// `parent`, as it was then.
#[derive(Clone, Debug, PartialEq)]
pub struct PointData {
    pub point: String,
    pub kind: Kind,
    pub parent: String,
    /// Its name in the product (the guard its delete checks).
    pub name: String,
    pub r#ref: String,
    pub kept: Option<String>,
    /// The preview's branch it was copied from.
    pub source: String,
    /// The masking rules it was masked by (the resource's digest then): never put back under
    /// other rules.
    pub mask: String,
}

#[derive(Clone, PartialEq)]
pub struct ResourceRow {
    pub kind: Kind,
    pub parent: String,
    pub mode: Mode,
    pub r#ref: Option<String>,
    pub state: ResourceState,
    pub error: Option<String>,
    pub bytes: i64,
    pub usd_month: f64,
    pub usd_hour: f64,
    pub spent_usd: f64,
    /// Credentials the product gave out once ([`crate::ports::Branched::kept`]).
    pub kept: Option<String>,
}

/// `kept` holds credentials: never printed.
impl std::fmt::Debug for ResourceRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceRow")
            .field("kind", &self.kind)
            .field("parent", &self.parent)
            .field("mode", &self.mode)
            .field("ref", &self.r#ref)
            .field("state", &self.state)
            .field("error", &self.error)
            .field("bytes", &self.bytes)
            .field("usd_month", &self.usd_month)
            .field("usd_hour", &self.usd_hour)
            .field("spent_usd", &self.spent_usd)
            .field("kept", &self.kept.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

pub struct Store {
    /// The screenshot links' key, once read (`signing_key`).
    signing: std::sync::OnceLock<Vec<u8>>,
    db: Db,
    rates: Rates,
    /// Seals a preview's own variables (rolld: with `ROLL_SECRET_KEY`); unset, they're kept as
    /// written, and read either way.
    pub sealer: std::sync::OnceLock<std::sync::Arc<dyn crate::ports::Sealer>>,
    /// Bumped after a write that may have recorded an event, on this node: wakes the followers
    /// waiting on [`Store::wait_events`] at once (another node's events are read on a short timer).
    events_tick: tokio::sync::watch::Sender<u64>,
    /// This node's reseal heartbeat (`store/reseal.rs`), started with the sealer, rotating or not.
    reseal_heartbeat: std::sync::OnceLock<roll_keyring::reseal::Heartbeat>,
}

const COLUMNS: &str = "id, project_id, slug, repo, change_id, branch, number, title, github_pr, head, trusted, desired, state, error, attempts, \
     next_at, asleep, reset_requested, last_reset_at, last_active_at, expires_at, created_by, created_at, updated_at, generation, runs, discover_at";

/// What a preview's sealed variables are bound to.
/// What the screenshot links' key is sealed to.
const SIGNING_AAD: &str = "preview-screenshot-links";

fn write_aad(preview: &str, id: &str) -> String {
    format!("preview-write:{preview}:{id}")
}

/// A project's `sessions.days` in ms.
pub fn days_ms(days: u32) -> i64 {
    i64::from(days) * 86_400_000
}

/// A session a team visitor's page sent, as [`Store::keep_session`] keeps it.
pub struct NewSession<'a> {
    pub preview: &'a str,
    pub project: &'a str,
    pub user: &'a str,
    pub handle: &'a str,
    pub service: &'a str,
    pub path: &'a str,
    pub why: &'a [&'a str],
    /// How long it runs (ms).
    pub ms: u64,
    /// Its timeline as its list says and searches it.
    pub log: &'a crate::recording::LogSummary,
}

/// What a project's list of kept sessions asks for ([`Store::project_sessions`]): each filter
/// unset when empty (`why`: `error`, `request`, `rage` or `sample`), kept after `since` and up to
/// `until` (ms), past `after` (a page's last `(at, id)`). `steps` (what its person did, in order:
/// `did`, then each `then`, a funnel) are read from each session's sealed summary by the engine;
/// here only the first step narrows the rows when it's an error or a status, by the plain
/// `errors` and `top_status`: every row read may have reached it, so a funnel counts each step of
/// the same rows.
#[derive(Clone, Debug, Default)]
pub struct SessionFilter {
    pub by: String,
    pub path: String,
    pub why: String,
    pub since: i64,
    pub until: Option<i64>,
    pub after: Option<(i64, String)>,
    pub steps: Vec<crate::recording::Step>,
}

impl SessionFilter {
    /// What the first step asks of the plain columns: some error, and a status of at least so much.
    fn narrows(&self) -> (bool, u16) {
        match self.steps.first() {
            Some(crate::recording::Step::Error) => (true, 0),
            Some(crate::recording::Step::Status(n)) => (false, *n),
            _ => (false, 0),
        }
    }
}

/// A project's saved filter of its kept sessions (docs/previews.md, "Saved filters"): a name and
/// the filter's own fields as the list's address gives them (`filter`, checked as the address is),
/// never anything of a session.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SavedFilter {
    pub id: String,
    pub name: String,
    pub filter: serde_json::Value,
    /// Who made it (their handle).
    pub by: String,
    pub at: i64,
}

/// The most saved filters a project keeps.
pub const SAVED_FILTERS: i64 = 50;

/// A row of a project's kept sessions: its preview, the session, and its sealed timeline summary.
pub struct ProjectSessionRow {
    pub preview: String,
    pub session: crate::Session,
    sealed_log: String,
}

/// A kept session's recording, opened: its JSON and the service whose page sent it.
pub struct KeptSession {
    pub json: String,
    pub service: String,
}

/// A note's recording, opened ([`Store::note_recording`]).
pub struct KeptNoteRecording {
    pub json: String,
    /// The service whose page sent it.
    pub service: String,
    /// Whose it is: `team`, or `share:<id>`.
    pub owner: String,
    /// Its row's token: what its replay assets are kept under.
    pub token: String,
}

/// What a note's recording is sealed to: its preview and its row.
fn recording_aad(preview: &str, token: &str) -> String {
    format!("preview-note-recording:{preview}:{token}")
}

/// What a kept session is sealed to: its preview and its row.
/// What a flow's sealed typed value starts with: a control character, which no value given
/// in the clear may hold (`FlowStep::ok`).
const SEALED_VALUE: &str = "\u{1}";

/// Whether `steps`' checkpoints fit beside the project's other flows' (`others`, their steps as
/// kept): [`crate::flows::MAX_FLOW_PAGES`] in all, what the runs side by side take, else a 409.
fn checkpoints_fit(others: &[String], steps: &[crate::flows::FlowStep]) -> Result<()> {
    let taken: usize = others.iter().map(|s| serde_json::from_str::<Vec<crate::flows::FlowStep>>(s).map_or(0, |s| crate::flows::checkpoints(&s))).sum();
    let max = crate::flows::MAX_FLOW_PAGES;
    if taken + crate::flows::checkpoints(steps) > max {
        return Err(Error::Conflict(format!("the project's flows would have {} checkpoints, past the {max} a project's flows hold: take one out of another flow first", taken + crate::flows::checkpoints(steps))));
    }
    Ok(())
}

/// What a flow's typed values are sealed to, before each one's step and field.
fn flow_aad(project: &str, flow: &str) -> String {
    format!("preview-flow:{project}:{flow}")
}

fn flow_value_aad(project: &str, flow: &str, step: usize, sel: &str) -> String {
    flow_step_aad(&flow_aad(project, flow), step, sel)
}

/// One typed value's, after its flow's [`flow_aad`].
fn flow_step_aad(flow: &str, step: usize, sel: &str) -> String {
    format!("{flow}:{step}:{sel}")
}

/// What a pasted value in a project's rules is sealed to: the project, its scope and its name.
fn rules_aad(project: &str, scope: &str, name: &str) -> String {
    format!("preview-rules:{project}:{scope}:{name}")
}

fn session_aad(preview: &str, id: &str) -> String {
    format!("preview-session:{preview}:{id}")
}

fn replay_asset_aad(preview: &str, digest: &str) -> String {
    format!("preview-replay-asset:{preview}:{digest}")
}

fn replay_asset_key_aad(preview: &str) -> String {
    format!("preview-replay-asset-key:{preview}")
}

/// What keeping one of a recording's pictures or fonts came to ([`Store::keep_replay_asset`]).
#[derive(Debug, PartialEq, Eq)]
pub enum AssetKept {
    /// Kept, new to the preview: its sealed bytes are counted.
    New,
    /// The preview had it already (another recording, or another place in this one): counted once.
    Shared,
    /// Past the project's [`crate::recording::PROJECT_SESSION_BYTES`] (a kept session's): not kept.
    Over,
    /// No such recording (gone since), or nothing is kept sealed here.
    Gone,
}

/// The previews whose replay assets a write's deletions may leave unused: one preview, or a
/// project's.
enum Pruned<'a> {
    Preview(&'a str),
    Project(&'a str),
}

/// Every replay asset no recording uses any more, gone, with the uses of recordings that are:
/// run in each write that deletes recordings, so an asset goes with the last one that shows it.
fn prune_replay_assets(c: &Conn<'_>, of: Pruned<'_>) -> code_sql::Result<()> {
    let (which, arg) = match of {
        Pruned::Preview(p) => ("preview_id = ?1", p),
        Pruned::Project(p) => ("preview_id IN (SELECT id FROM previews WHERE project_id = ?1)", p),
    };
    c.execute(
        &format!(
            "DELETE FROM replay_asset_uses WHERE {which} \
             AND NOT EXISTS (SELECT 1 FROM note_recordings r WHERE r.preview_id = replay_asset_uses.preview_id AND r.token = replay_asset_uses.rec) \
             AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.preview_id = replay_asset_uses.preview_id AND s.id = replay_asset_uses.rec)"
        ),
        [arg],
    )?;
    c.execute(&format!("DELETE FROM replay_assets WHERE {which} AND NOT EXISTS (SELECT 1 FROM replay_asset_uses u WHERE u.preview_id = replay_assets.preview_id AND u.digest = replay_assets.digest)"), [arg])?;
    c.execute(
        &format!(
            "DELETE FROM replay_asset_skips WHERE {which} \
             AND NOT EXISTS (SELECT 1 FROM note_recordings r WHERE r.preview_id = replay_asset_skips.preview_id AND r.token = replay_asset_skips.rec) \
             AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.preview_id = replay_asset_skips.preview_id AND s.id = replay_asset_skips.rec)"
        ),
        [arg],
    )?;
    Ok(())
}

/// A project's kept sessions' sealed bytes, with those of the replay assets its sessions show,
/// each once: what [`crate::recording::PROJECT_SESSION_BYTES`] bounds.
fn project_session_bytes(c: &Conn<'_>, project: &str) -> code_sql::Result<i64> {
    let sessions: i64 = c.query_row("SELECT COALESCE(SUM(stored), 0) FROM sessions WHERE project_id = ?", [project], |r| r.get(0))?;
    // Failed flows' runs' recordings count as kept sessions do.
    let flows: i64 = c.query_row("SELECT COALESCE(SUM(stored), 0) FROM flow_recordings WHERE project_id = ?", [project], |r| r.get(0))?;
    let assets: i64 = c.query_row(
        "SELECT COALESCE(SUM(a.stored), 0) FROM replay_assets a WHERE EXISTS (SELECT 1 FROM replay_asset_uses u JOIN sessions s ON s.preview_id = u.preview_id AND s.id = u.rec \
         WHERE u.preview_id = a.preview_id AND u.digest = a.digest AND s.project_id = ?1)",
        [project],
        |r| r.get(0),
    )?;
    Ok(sessions + flows + assets)
}

/// The project's sessions' bytes ([`project_session_bytes`]) held under
/// [`crate::recording::PROJECT_SESSION_BYTES`]: the oldest go first, sampled sessions before
/// everything else, then sessions where something went wrong and failed flows' runs' recordings
/// alike, by when each was kept.
fn hold_session_bytes(c: &Conn<'_>, project: &str) -> code_sql::Result<()> {
    let mut total = project_session_bytes(c, project)?;
    if total <= crate::recording::PROJECT_SESSION_BYTES as i64 {
        return Ok(());
    }
    // (sampled first, when, which table, its preview or flow, its id)
    let mut rows: Vec<(i64, i64, bool, String, String)> = c.query("SELECT CASE WHEN why = '' THEN 0 ELSE 1 END, at, preview_id, id FROM sessions WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, false, r.get(2)?, r.get(3)?)))?;
    rows.extend(c.query("SELECT run_at, flow_id FROM flow_recordings WHERE project_id = ?", [project], |r| Ok((1, r.get(0)?, true, r.get(1)?, String::new())))?);
    rows.sort();
    for (_, _, flow, of, id) in rows {
        if total <= crate::recording::PROJECT_SESSION_BYTES as i64 {
            break;
        }
        if flow {
            c.execute("DELETE FROM flow_recordings WHERE project_id = ? AND flow_id = ?", [project, &of])?;
        } else {
            c.execute("DELETE FROM sessions WHERE preview_id = ? AND id = ?", [&of, &id])?;
            prune_replay_assets(c, Pruned::Preview(&of))?;
        }
        total = project_session_bytes(c, project)?;
    }
    Ok(())
}

fn flow_recording_aad(project: &str, flow: &str, run_at: i64) -> String {
    format!("preview-flow-recording:{project}:{flow}:{run_at}")
}

fn session_log_aad(preview: &str, id: &str) -> String {
    format!("preview-session-log:{preview}:{id}")
}

fn draft_aad(preview: &str, token: &str) -> String {
    format!("preview-note-draft:{preview}:{token}")
}

fn vars_aad(id: &str) -> String {
    format!("preview-vars:{id}")
}

/// What a branch's product handed out once (`kept`: a stream's SASL secret, a queue user's
/// password, a search branch's keys), bound to its row: the preview, the resource, and the
/// earlier push or restore point it's a copy for (`""` for the live branch).
fn kept_aad(id: &str, kind: Kind, parent: &str, of: &str) -> String {
    format!("preview-kept:{id}:{}:{parent}:{of}", kind.as_str())
}

/// In `discover_wanted`, in a project's place: every project (a node's feed lagged).
pub const DISCOVER_ALL: &str = "*";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    let desired: String = r.get(11)?;
    let state: String = r.get(12)?;
    let reset: Option<String> = r.get(17)?;
    Ok(Row {
        id: r.get(0)?,
        project_id: r.get(1)?,
        slug: r.get(2)?,
        repo: r.get(3)?,
        change_id: r.get(4)?,
        branch: r.get(5)?,
        number: r.get(6)?,
        title: r.get(7)?,
        github_pr: r.get(8)?,
        head: r.get(9)?,
        trusted: r.get::<_, i64>(10)? != 0,
        desired: if desired == "deleted" { Desired::Deleted } else { Desired::Active },
        state: State::parse(&state).map_err(|e| code_sql::Error::Conversion(e.to_string()))?,
        error: r.get(13)?,
        attempts: r.get(14)?,
        next_at: r.get(15)?,
        asleep: r.get::<_, i64>(16)? != 0,
        reset_requested: reset.and_then(|s| serde_json::from_str(&s).ok()),
        last_reset_at: r.get(18)?,
        last_active_at: r.get(19)?,
        expires_at: r.get(20)?,
        created_by: r.get(21)?,
        created_at: r.get(22)?,
        updated_at: r.get(23)?,
        generation: r.get(24)?,
        runs: r.get(25)?,
        discover_at: r.get(26)?,
    })
}

fn resource_row(r: &code_sql::Row<'_>) -> code_sql::Result<ResourceRow> {
    let kind: String = r.get(0)?;
    let mode: String = r.get(2)?;
    let state: String = r.get(4)?;
    Ok(ResourceRow {
        kind: Kind::parse(&kind).map_err(|e| code_sql::Error::Conversion(e.to_string()))?,
        parent: r.get(1)?,
        mode: Mode::parse(&mode),
        r#ref: r.get(3)?,
        state: ResourceState::parse(&state),
        error: r.get(5)?,
        bytes: r.get(6)?,
        usd_month: r.get(7)?,
        usd_hour: r.get(8)?,
        spent_usd: r.get(9)?,
        kept: r.get(10)?,
    })
}

const RESOURCE_COLUMNS: &str = "kind, parent, mode, ref, state, error, bytes, usd_month, usd_hour, spent_usd, kept";

fn service_row(r: &code_sql::Row<'_>) -> code_sql::Result<(Service, i64)> {
    let state: String = r.get(6)?;
    Ok((
        Service {
            name: r.get(0)?,
            repo: r.get(1)?,
            host: r.get(2)?,
            url: r.get(3)?,
            revision: r.get(4)?,
            deployed: r.get(5)?,
            state: ServiceState::parse(&state),
            error: r.get(7)?,
            memory_mb: r.get(8)?,
            share_url: None,
            worker: r.get::<_, i64>(11)? != 0,
        },
        // Running time counts for the month it was recorded in.
        if r.get::<_, i64>(10)? == month_start(code_sql::now_ms()) { r.get(9)? } else { 0 },
    ))
}

const SERVICE_COLUMNS: &str = "name, repo, host, url, revision, deployed, state, error, memory_mb, active_ms, active_month, worker";

/// Whether `s` holds any preview's egress to listed hosts, so its proxies' refusals are worth
/// asking for (`settings.egress_watch`): a rule of `roll` for the project's own previews or its
/// forks', with hosts listed. Which previews of the project it is, [`Settings::egress_for`] says.
pub(crate) fn egress_watch_of(s: &Settings) -> bool {
    !s.egress_hosts.is_empty() && (s.egress_for(true) == crate::settings::EgressRule::Roll || s.egress_for(false) == crate::settings::EgressRule::Roll)
}

fn json_list(v: &Option<Vec<String>>) -> Option<String> {
    v.as_ref().map(|l| serde_json::to_string(l).expect("JSON"))
}

impl Store {
    pub fn open(target: &Target, pg: code_sql::PgOptions) -> Result<Store> {
        let db = match target {
            // Tests run on Postgres too (`ROLL_CODE_TEST_DATABASE`), as a cluster's store does.
            Target::Sqlite(_) if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|u| !u.is_empty()) => Db::open_or_test(target, "previews")?,
            Target::Sqlite(path) => Db::open_sqlite(path, code_sql::SqliteOptions { readers: 2, cache_kib: 2 << 10 })?,
            Target::Postgres { url, schema } => Db::connect(url, schema, pg)?,
        };
        Store::new(db)
    }

    pub fn new(db: Db) -> Result<Store> {
        db.ensure_schema(SCHEMA)?;
        if !db.has_column("previews", "token")? {
            db.add_column("previews", "token", "TEXT")?;
        }
        if !db.has_column("previews", "generation")? {
            db.add_column("previews", "generation", "INTEGER NOT NULL DEFAULT 0")?;
        }
        // Rows from before access tokens: each gets one (a missing token never lets a request
        // through).
        let untokened: Vec<String> = db.read(|c| c.query("SELECT id FROM previews WHERE token IS NULL OR token = ''", (), |r| r.get(0)))?;
        for id in untokened {
            let t = new_token();
            db.write(|c| c.execute("UPDATE previews SET token = ? WHERE id = ? AND (token IS NULL OR token = '')", params![t, id]).map(drop))?;
        }
        if !db.has_column("services", "active_month")? {
            db.add_column("services", "active_month", "INTEGER NOT NULL DEFAULT 0")?;
        }
        for col in ["config", "healthy"] {
            if !db.has_column("services", col)? {
                db.add_column("services", col, "TEXT")?;
            }
        }
        // A worker (`roll.toml` `worker = true`): a row with no URL, whose host no request reaches.
        if !db.has_column("services", "worker")? {
            db.add_column("services", "worker", "INTEGER NOT NULL DEFAULT 0")?;
        }
        // Skew protection (`roll.toml` `skew_protection`), as of its last deploy.
        if !db.has_column("services", "skew")? {
            db.add_column("services", "skew", "INTEGER NOT NULL DEFAULT 0")?;
        }
        // Who made a share link (`usr_…`: a person, or the person behind their token; none for the
        // operator), and when it was last asked whether they still may.
        if !db.has_column("shares", "maker")? {
            db.add_column("shares", "maker", "TEXT")?;
        }
        if !db.has_column("shares", "maker_checked")? {
            db.add_column("shares", "maker_checked", "INTEGER NOT NULL DEFAULT 0")?;
        }
        // Who made a project's bypass secret and each deploy hook (`created_by`: their handle;
        // `maker`: the person, `usr_…`), as a share link has. One from before has neither and
        // stays the operator's: it works until rotated or deleted.
        for (table, column, kind) in [("bypass", "created_by", "TEXT"), ("bypass", "maker", "TEXT"), ("bypass", "maker_checked", "INTEGER NOT NULL DEFAULT 0"), ("hooks", "created_by", "TEXT"), ("hooks", "maker", "TEXT")] {
            if !db.has_column(table, column)? {
                db.add_column(table, column, kind)?;
            }
        }
        // Who a share link is for, and whether its visitors may leave notes (as guests).
        // What a page's change against the baseline is (`visual::compare`'s signature).
        // How a note's crop was taken, when as its reviewer saw it.
        if !db.has_column("note_crops", "seen")? {
            db.add_column("note_crops", "seen", "TEXT")?;
        }
        // A note's picture its reviewer took themselves (`team`, `guest`), and its type when it
        // isn't a PNG.
        if !db.has_column("note_crops", "own")? {
            db.add_column("note_crops", "own", "TEXT")?;
        }
        // A kept session's timeline, as its list says and searches it (sealed; `''` from before).
        if !db.has_column("sessions", "log")? {
            db.add_column("sessions", "log", "TEXT NOT NULL DEFAULT ''")?;
        }
        // What a filter on errors and statuses reads in the clear (0 for one kept before).
        if !db.has_column("sessions", "errors")? {
            db.add_column("sessions", "errors", "INTEGER NOT NULL DEFAULT 0")?;
        }
        if !db.has_column("sessions", "top_status")? {
            db.add_column("sessions", "top_status", "INTEGER NOT NULL DEFAULT 0")?;
        }
        // Whose visit's page sent what waits for a note (`visit:<hash>`: [`Store::take_upload`]'s
        // key, never anything of the person): the waiting rows are capped per visitor, so nobody
        // pushes out another reviewer's before their note claims it. A row from before has none.
        for table in ["own_screens", "note_requests", "note_recordings", "note_drafts"] {
            if !db.has_column(table, "visitor")? {
                db.add_column(table, "visitor", "TEXT NOT NULL DEFAULT ''")?;
            }
        }
        if !db.has_column("note_crops", "mime")? {
            db.add_column("note_crops", "mime", "TEXT")?;
        }
        if !db.has_column("page_shots", "base_sig")? {
            db.add_column("page_shots", "base_sig", "TEXT")?;
        }
        if !db.has_column("shares", "label")? {
            db.add_column("shares", "label", "TEXT NOT NULL DEFAULT ''")?;
        }
        if !db.has_column("shares", "notes")? {
            db.add_column("shares", "notes", "INTEGER NOT NULL DEFAULT 0")?;
        }
        if !db.has_column("previews", "idled")? {
            db.add_column("previews", "idled", "INTEGER NOT NULL DEFAULT 0")?;
        }
        if !db.has_column("previews", "seed_needed")? {
            db.add_column("previews", "seed_needed", "INTEGER NOT NULL DEFAULT 1")?;
        }
        for (col, ty) in [("tried", "TEXT"), ("prev_head", "TEXT"), ("prev_png", "TEXT"), ("change_bp", "INTEGER"), ("speed", "TEXT"), ("prev_speed", "TEXT"), ("health", "TEXT"), ("phone_png", "TEXT"), ("prev_phone_png", "TEXT"), ("phone_change_bp", "INTEGER"), ("a11y", "TEXT"), ("base_preview", "TEXT"), ("base_branch", "TEXT"), ("base_change_bp", "INTEGER"), ("base_phone_bp", "INTEGER"), ("base_head", "TEXT"), ("base_speed", "TEXT"), ("base_a11y", "TEXT"), ("base_health", "TEXT"), ("text", "TEXT"), ("base_text", "TEXT"), ("links", "TEXT"), ("base_links", "TEXT"), ("api", "TEXT"), ("base_api", "TEXT"), ("base_api_breaking", "TEXT"), ("base_api_unread", "INTEGER"), ("base_sig", "TEXT")] {
            if !db.has_column("screenshots", col)? {
                db.add_column("screenshots", col, ty)?;
            }
        }
        for col in ["speed", "a11y", "health"] {
            if !db.has_column("base_history", col)? {
                db.add_column("base_history", col, "TEXT")?;
            }
        }
        if !db.has_column("resources", "mask_digest")? {
            db.add_column("resources", "mask_digest", "TEXT")?;
        }
        if !db.has_column("note_mail_prefs", "preview_mail")? {
            db.add_column("note_mail_prefs", "preview_mail", "INTEGER NOT NULL DEFAULT 1")?;
        }
        // Why a tell's person is told (`notes::Why`): what their own setting weighs.
        if !db.has_column("note_tells", "why")? {
            db.add_column("note_tells", "why", "TEXT NOT NULL DEFAULT 'thread'")?;
        }
        // The branch's own schema lines as it was made (JSON), for `schema::diff_since`.
        // What an earlier push's copy of the data holds and costs (read with the branches').
        // And the branch it was copied from (its delete's guard, for products that check it).
        for (col, ty) in [("bytes", "INTEGER NOT NULL DEFAULT 0"), ("usd_month", "REAL NOT NULL DEFAULT 0"), ("spent_usd", "REAL NOT NULL DEFAULT 0"), ("source", "TEXT NOT NULL DEFAULT ''")] {
            if !db.has_column("pinned_data", col)? {
                db.add_column("pinned_data", col, ty)?;
            }
        }
        if !db.has_column("resources", "base_schema")? {
            db.add_column("resources", "base_schema", "TEXT")?;
        }
        for col in ["text", "links", "page_reports", "api"] {
            if !db.has_column("base_history", col)? {
                db.add_column("base_history", col, "TEXT")?;
            }
        }
        // `base_none`: why a page wasn't compared with the baseline (a flow's checkpoint main
        // hasn't replayed with the same steps).
        for col in ["report", "against", "base_none"] {
            if !db.has_column("page_shots", col)? {
                db.add_column("page_shots", col, "TEXT")?;
            }
        }
        if !db.has_column("previews", "vars")? {
            db.add_column("previews", "vars", "TEXT")?;
        }
        if !db.has_column("services", "shot_key")? {
            db.add_column("services", "shot_key", "TEXT")?;
        }
        for col in ["kept_until", "goes_at"] {
            if !db.has_column("previews", col)? {
                db.add_column("previews", col, "INTEGER")?;
            }
        }
        // The page the change is about, and the description's line it was last read from
        // (`page.rs`).
        for col in ["page", "page_said"] {
            if !db.has_column("previews", col)? {
                db.add_column("previews", col, "TEXT")?;
            }
        }
        // What only time makes due for the discovering node, read by index on every pass of its
        // (`Store::discover_due`); a row from before has none until its project is next discovered.
        if !db.has_column("previews", "discover_at")? {
            db.add_column("previews", "discover_at", "INTEGER")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS previews_discover_at ON previews (discover_at);")?;
        // Whether the project's rules hold any of its previews to listed hosts (`egress_watch_of`):
        // a node's timer pass reads the previews of those projects only (`Store::egress_watched`).
        let derive = !db.has_column("settings", "egress_watch")?;
        if derive {
            db.add_column("settings", "egress_watch", "INTEGER NOT NULL DEFAULT 0")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS settings_egress_watch ON settings (egress_watch);")?;
        if !db.has_column("previews", "rebuilds")? {
            db.add_column("previews", "rebuilds", "INTEGER NOT NULL DEFAULT 0")?;
        }
        for col in ["release_ms", "prev_release_ms"] {
            if !db.has_column("previews", col)? {
                db.add_column("previews", col, "INTEGER")?;
            }
        }
        // `failed_told`: the head whose failure its change's author was mailed about (once a head,
        // `Store::add_failed_tell`).
        for col in ["released", "schema_head", "schema_changes", "runs", "ran_head", "teardown_error", "schema_risks", "reported_by", "failed_told"] {
            if !db.has_column("previews", col)? {
                db.add_column("previews", col, "TEXT")?;
            }
        }
        if !db.has_column("visit_tickets", "handle")? {
            db.add_column("visit_tickets", "handle", "TEXT NOT NULL DEFAULT ''")?;
        }
        // The end of the session a ticket was handed on from (none: a dashboard's ticket).
        if !db.has_column("visit_tickets", "session_until")? {
            db.add_column("visit_tickets", "session_until", "INTEGER")?;
        }
        if !db.has_column("shares", "opened_day")? {
            db.add_column("shares", "opened_day", "INTEGER")?;
        }
        // A webhook URL (one path, no cookie) is a share row with its path; a share link has none.
        if !db.has_column("shares", "path")? {
            db.add_column("shares", "path", "TEXT")?;
        }
        // A webhook URL's service: its token opens its path there only.
        if !db.has_column("shares", "service")? {
            db.add_column("shares", "service", "TEXT")?;
        }
        if !db.has_column("shares", "hits")? {
            db.add_column("shares", "hits", "INTEGER NOT NULL DEFAULT 0")?;
        }
        if !db.has_column("shares", "last_at")? {
            db.add_column("shares", "last_at", "INTEGER")?;
        }
        let store = Store { db, rates: Rates::default(), signing: std::sync::OnceLock::new(), sealer: std::sync::OnceLock::new(), events_tick: tokio::sync::watch::channel(0).0, reseal_heartbeat: std::sync::OnceLock::new() };
        // Rules stored before the column: derived once, here.
        if derive {
            store.rederive_egress_watch()?;
        }
        // Rules stored with the check rules under `github` (before 2026-12): in today's shape.
        store.upgrade_rules()?;
        Ok(store)
    }

    pub fn now_ms(&self) -> Result<i64> {
        Ok(self.db.now_ms()?)
    }

    // ── settings ──

    /// A project's rules: the defaults when it never saved any. Ones that are stored and can't be
    /// read are an error ([`Error::RulesUnread`]), never the defaults: those would copy what the
    /// project left out, and hold nothing it asked to have held.
    pub fn settings(&self, project: &str) -> Result<Settings> {
        Ok(self.stored_settings(project)?.unwrap_or_default())
    }

    /// A project's rules as stored: `None` only when it never saved any. Ones that don't parse (a
    /// newer version's, say) or whose sealed values don't open are [`Error::RulesUnread`].
    pub fn stored_settings(&self, project: &str) -> Result<Option<Settings>> {
        let raw: Option<String> = self.db.read(|c| c.query_row("SELECT json FROM settings WHERE project_id = ?", [project], |r| r.get(0)).optional())?;
        raw.map(|s| self.open_rules(project, parse_rules(project, &s)?)).transpose()
    }

    /// The rules a preview is shown and reported by: its project's, or, while those can't be read,
    /// the ones that say and open the least. No link carries a token, a rule that holds the change
    /// isn't let go of (a fact that isn't there holds it), and nothing new is posted to its pull
    /// request. For showing, and for a push to a Git URL service ([`crate::Engine::git_push`]),
    /// which by these makes no preview and only follows or deletes those there are: nothing is
    /// copied or started by them.
    pub fn settings_to_show(&self, project: &str) -> Result<Settings> {
        match self.settings(project) {
            Err(Error::RulesUnread { .. }) => Ok(Settings {
                access: crate::settings::Access::Team,
                egress: crate::settings::EgressRule::Roll,
                traces: true,
                notes: crate::settings::NotesRule::Check,
                github: crate::settings::GithubRule { comment: false, status: false, deployment: false },
                ..Default::default()
            }),
            read => read,
        }
    }

    /// The rules' variables (`env`, `env_for`) with each pasted value sealed (`v1:…`, bound to
    /// the project, its scope and its name) or, `open`, opened. A reference isn't a secret and
    /// stays as it is. Sealing with no key refuses: a pasted value is never written in the clear.
    /// A replay's sign-in's body (`replay_login.body`) is sealed whole, bound to the project: a
    /// value in it may be a password. With no key, only a body of nothing but `$NAME`s and
    /// references is kept (as it is: it holds no value of its own). The app's sign-in's steps
    /// (`checks.login.steps`) are sealed whole the same way where one types a value of its own;
    /// steps of nothing but `$NAME`s stay as they are.
    fn rules_values(&self, project: &str, mut s: Settings, open: bool) -> Result<Settings> {
        let aad = |scope: &str, name: &str| rules_aad(project, scope, name);
        let each = |scope: &str, vars: &mut std::collections::BTreeMap<String, String>| -> Result<()> {
            for (k, v) in vars.iter_mut() {
                if crate::settings::is_reference(v) {
                    continue;
                }
                if open {
                    if v.starts_with("v1:") {
                        let sealer = self.sealer.get().ok_or_else(|| Error::Internal(format!("{project}'s preview rules hold values sealed with ROLL_SECRET_KEY, which this node doesn't have")))?;
                        *v = sealer.open(&aad(scope, k), v).ok_or_else(|| Error::Internal(format!("{project}'s preview rule {k} doesn't open with this ROLL_SECRET_KEY")))?;
                    }
                } else if !v.starts_with("v1:") {
                    let sealer = self.sealer.get().ok_or_else(|| Error::BadRequest(format!("{scope}: {k}: a value in the preview rules is kept sealed with ROLL_SECRET_KEY, which this node doesn't have: set it, or name the value in roll secrets (roll://ENV/KEY)")))?;
                    *v = sealer.seal(&aad(scope, k), v);
                }
            }
            Ok(())
        };
        each("env", &mut s.env)?;
        for (pattern, vars) in s.env_for.iter_mut() {
            each(&format!("env_for {pattern}"), vars)?;
        }
        if let Some(login) = &mut s.replay_login {
            let aad = aad(crate::settings::REPLAY_LOGIN_SCOPE, "body");
            match (open, login.body.sealed(), self.sealer.get()) {
                (true, Some(sealed), Some(sealer)) => {
                    let opened = sealer.open(&aad, sealed).and_then(|json| crate::settings::LoginBody::from_json(&json));
                    login.body = opened.ok_or_else(|| Error::Internal(format!("{project}'s replay_login doesn't open with this ROLL_SECRET_KEY")))?;
                }
                (true, Some(_), None) => return Err(Error::Internal(format!("{project}'s replay_login is sealed with ROLL_SECRET_KEY, which this node doesn't have"))),
                (false, None, Some(sealer)) => login.body = crate::settings::LoginBody::at_rest(sealer.seal(&aad, &login.body.json())),
                (false, None, None) if login.body.has_literal() => {
                    return Err(Error::BadRequest("replay_login: body: a value in it is kept sealed with ROLL_SECRET_KEY, which this node doesn't have: set it, or name the value as a variable of the preview's ($NAME) or in roll secrets (roll://ENV/KEY)".into()));
                }
                _ => {}
            }
        }
        // The app's sign-in for the first service (`checks.login`), and each service's for its
        // flows (`checks.logins`), each bound to its own name.
        let logins = s.checks.login.iter_mut().map(|l| (crate::settings::GITHUB_LOGIN_SCOPE.to_string(), l)).chain(s.checks.logins.iter_mut().map(|(svc, l)| (crate::settings::logins_scope(svc), l)));
        for (scope, login) in logins {
            let aad = aad(&scope, "steps");
            match (open, login.steps.sealed(), self.sealer.get()) {
                (true, Some(sealed), Some(sealer)) => {
                    let opened = sealer.open(&aad, sealed).and_then(|json| crate::settings::LoginSteps::from_json(&json));
                    login.steps = opened.ok_or_else(|| Error::Internal(format!("{project}'s {scope} doesn't open with this ROLL_SECRET_KEY")))?;
                }
                (true, Some(_), None) => return Err(Error::Internal(format!("{project}'s {scope} is sealed with ROLL_SECRET_KEY, which this node doesn't have"))),
                (false, None, Some(sealer)) if !login.steps.literals().is_empty() => login.steps = crate::settings::LoginSteps::at_rest(sealer.seal(&aad, &login.steps.json())),
                (false, None, None) if !login.steps.literals().is_empty() => {
                    return Err(Error::BadRequest(format!("{scope}: steps: a typed value is kept sealed with ROLL_SECRET_KEY, which this node doesn't have: set it, or name the value as a variable of the preview's ($NAME)")));
                }
                _ => {}
            }
        }
        Ok(s)
    }

    fn open_rules(&self, project: &str, s: Settings) -> Result<Settings> {
        self.rules_values(project, s, true).map_err(|e| Error::RulesUnread { project: project.into(), why: e.to_string() })
    }

    /// The deployment key, from now on: what's kept in the clear from before (the rules' pasted
    /// values, previews' own variables, the screenshot links' key, what branches' products
    /// handed out once) is sealed in one write that leaves nothing of it in the file
    /// (`write_erasing`).
    pub fn set_sealer(&self, sealer: std::sync::Arc<dyn crate::ports::Sealer>) -> Result<()> {
        if self.sealer.set(sealer).is_err() {
            return Ok(());
        }
        self.start_reseal_heartbeat();
        self.seal_what_is_clear(|| {})
    }

    /// What's kept in the clear from before `set_sealer`, sealed: read, sealed outside the write,
    /// then each value written back only where it's still the one read (a compare-and-swap). One
    /// changed in between (the reseal sweep moving a project's rules onto a newer key, a person's
    /// edit) is left as it is: written since the sealer was set, it's sealed already. `between`
    /// runs after the reads (tests interleave a write there).
    fn seal_what_is_clear(&self, between: impl FnOnce()) -> Result<()> {
        /// A branch's credentials kept in the clear: (table, its copy's column, preview, copy,
        /// kind, parent, sealed, as read).
        type ClearKept = (&'static str, &'static str, String, String, String, String, String, String);
        let settings: Vec<(String, String)> = self.db.read(|c| c.query("SELECT project_id, json FROM settings", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        let vars: Vec<(String, String)> = self.db.read(|c| c.query("SELECT id, vars FROM previews WHERE vars IS NOT NULL AND vars NOT LIKE 'v1:%'", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut rules = Vec::new();
        for (project, json) in settings {
            let Some(s) = Settings::parse(&json) else { continue };
            let sealed = serde_json::to_string(&self.rules_values(&project, s, false)?).expect("JSON");
            if sealed != json {
                rules.push((project, sealed, json));
            }
        }
        let sealer = self.sealer.get().expect("set above").clone();
        let vars: Vec<(String, String, String)> = vars.into_iter().map(|(id, plain)| (id.clone(), sealer.seal(&vars_aad(&id), &plain), plain)).collect();
        let key: Option<String> = self.db.read(|c| c.query_row("SELECT value FROM keys WHERE name = 'screenshots' AND value NOT LIKE 'v1:%'", (), |r| r.get(0)).optional())?;
        let key = key.map(|k| (sealer.seal(SIGNING_AAD, &k), k));
        // `kept` of the live branches, earlier pushes' copies and restore points: (table, its
        // copy's column, preview, copy, kind, parent, sealed).
        let mut kept: Vec<ClearKept> = Vec::new();
        for (table, of) in [("resources", "''"), ("pinned_data", "revision"), ("restore_points", "point")] {
            let rows: Vec<(String, String, String, String, String)> = self.db.read(|c| c.query(&format!("SELECT preview_id, {of}, kind, parent, kept FROM {table} WHERE kept IS NOT NULL AND kept NOT LIKE 'v1:%'"), (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))))?;
            for (id, copy, k, parent, plain) in rows {
                let Ok(kind) = Kind::parse(&k) else { continue };
                kept.push((table, of, id.clone(), copy.clone(), k, parent.clone(), sealer.seal(&kept_aad(&id, kind, &parent, &copy), &plain), plain));
            }
        }
        if rules.is_empty() && vars.is_empty() && key.is_none() && kept.is_empty() {
            return Ok(());
        }
        between();
        self.db.write_erasing(|c| {
            for (project, json, was) in &rules {
                c.execute("UPDATE settings SET json = ? WHERE project_id = ? AND json = ?", params![json, project, was])?;
            }
            for (id, sealed, was) in &vars {
                c.execute("UPDATE previews SET vars = ? WHERE id = ? AND vars = ?", params![sealed, id, was])?;
            }
            if let Some((k, was)) = &key {
                c.execute("UPDATE keys SET value = ? WHERE name = 'screenshots' AND value = ?", [k.as_str(), was.as_str()])?;
            }
            for (table, _, id, copy, kind, parent, sealed, was) in &kept {
                match *table {
                    "resources" => c.execute("UPDATE resources SET kept = ? WHERE preview_id = ? AND kind = ? AND parent = ? AND kept = ?", params![sealed, id, kind, parent, was])?,
                    "pinned_data" => c.execute("UPDATE pinned_data SET kept = ? WHERE preview_id = ? AND revision = ? AND kind = ? AND parent = ? AND kept = ?", params![sealed, id, copy, kind, parent, was])?,
                    _ => c.execute("UPDATE restore_points SET kept = ? WHERE preview_id = ? AND point = ? AND kind = ? AND parent = ? AND kept = ?", params![sealed, id, copy, kind, parent, was])?,
                };
            }
            Ok::<_, Error>(())
        })
    }

    /// Projects with previews on, and those whose rules can't be read: one's rules never stop
    /// the others from being discovered.
    pub fn enabled_projects(&self) -> Result<EnabledProjects> {
        let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT project_id, json FROM settings ORDER BY project_id", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut out = EnabledProjects::default();
        for (project, json) in rows {
            let rules = match parse_rules(&project, &json) {
                Ok(s) if !s.enabled => continue,
                Ok(s) => self.open_rules(&project, s),
                Err(e) => Err(e),
            };
            match rules {
                Ok(s) => out.enabled.push((project, s)),
                Err(e) => {
                    tracing::warn!(%project, error = %e, "previews: a project's rules can't be read");
                    out.unread.push(project);
                }
            }
        }
        Ok(out)
    }

    /// Projects whose stored rules parse and say previews are off (rules that don't parse,
    /// a newer version's, say, are neither on nor off: nothing is deleted for them).
    pub fn disabled_projects(&self) -> Result<Vec<String>> {
        let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT project_id, json FROM settings ORDER BY project_id", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        Ok(rows.into_iter().filter(|(_, j)| Settings::parse(j).is_some_and(|s| !s.enabled)).map(|(p, _)| p).collect())
    }

    /// Every project's rules stored in an older shape (the check rules under `github`, before
    /// 2026-12) rewritten in today's ([`crate::settings::upgrade`]) as JSON, nothing opened: what's
    /// sealed in them moves as it is, under the associated data it was sealed with. Each only where
    /// it's still what was read. A node still running an older version may write the old shape
    /// meanwhile: [`Settings::parse`] reads that as today's, and the next start moves it. How many
    /// were.
    pub fn upgrade_rules(&self) -> Result<usize> {
        let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT project_id, json FROM settings ORDER BY project_id", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut moved = 0;
        for (project, json) in rows {
            let Ok(mut rules) = serde_json::from_str::<serde_json::Value>(&json) else { continue };
            let was = rules.clone();
            crate::settings::upgrade(&mut rules);
            if rules != was {
                moved += self.db.write(|c| c.execute("UPDATE settings SET json = ? WHERE project_id = ? AND json = ?", params![rules.to_string(), project, json]))?;
            }
        }
        Ok(moved)
    }

    /// `egress_watch` derived again from every project's stored rules, written where it differs:
    /// how many did. [`Store::put_settings`] keeps it in the rules' own write; this is for rules
    /// stored before the column, or by a node still running a version without it (the sweep's
    /// safety net). Rules that don't parse keep what they have.
    pub fn rederive_egress_watch(&self) -> Result<usize> {
        let rows: Vec<(String, String, i64)> = self.db.read(|c| c.query("SELECT project_id, json, egress_watch FROM settings ORDER BY project_id", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let stale: Vec<(String, String, i64)> = rows.into_iter().filter_map(|(p, j, had)| Settings::parse(&j).map(|s| egress_watch_of(&s) as i64).filter(|w| *w != had).map(|w| (p, j, w))).collect();
        for (project, json, watch) in &stale {
            // Only the rules that were read: ones saved meanwhile derived their own.
            self.db.write(|c| c.execute("UPDATE settings SET egress_watch = ? WHERE project_id = ? AND json = ?", params![watch, project, json]).map(drop))?;
        }
        Ok(stale.len())
    }

    /// The active previews of the projects whose rules hold any preview to listed hosts
    /// (`egress_watch`, by its index, then `previews_project`): what a node's timer pass asks the
    /// egress proxies about. None of any other project is read.
    pub fn egress_watched(&self) -> Result<Vec<Row>> {
        Ok(self.db.read(|c| {
            c.query(&format!("SELECT {COLUMNS} FROM previews WHERE desired = 'active' AND project_id IN (SELECT project_id FROM settings WHERE egress_watch = 1) ORDER BY created_at DESC, id"), (), row)
        })?)
    }

    /// The projects with a preview whose `discover_at` has come (read by `previews_discover_at`,
    /// so a pass with none due reads no row): a TTL's warning or its end, on time.
    pub fn discover_due(&self, now: i64) -> Result<Vec<String>> {
        Ok(self.db.read(|c| c.query("SELECT DISTINCT project_id FROM previews WHERE discover_at <= ? AND desired = 'active' ORDER BY project_id", params![now], |r| r.get(0)))?)
    }

    /// What deleted previews of `project` cost this month (live ones count their own).
    pub fn spent(&self, project: &str, month: i64) -> Result<f64> {
        Ok(self.db.read(|c| c.query_row("SELECT usd FROM spend WHERE project_id = ? AND month = ?", params![project, month], |r| r.get::<_, f64>(0)).optional())?.unwrap_or(0.0))
    }

    pub fn add_spend(&self, project: &str, month: i64, usd: f64) -> Result<()> {
        self.db.write(|c| {
            c.execute(
                "INSERT INTO spend (project_id, month, usd) VALUES (?, ?, ?) ON CONFLICT (project_id, month) DO UPDATE SET usd = spend.usd + excluded.usd",
                params![project, month, usd],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// The highest budget alert level (percent) sent for `project` this `month` against a budget
    /// of `max_usd`, if any (a new budget is alerted on afresh).
    pub fn alerted(&self, project: &str, month: i64, max_usd: f64) -> Result<Option<i64>> {
        Ok(self.db.read(|c| c.query_row("SELECT MAX(level) FROM budget_alerts WHERE project_id = ? AND month = ? AND max_usd = ?", params![project, month, max_usd], |r| r.get(0)))?)
    }

    /// Record that the alert at `level` was queued (after it was: a crash repeats one, never
    /// loses one).
    pub fn set_alerted(&self, project: &str, month: i64, max_usd: f64, level: i64) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO budget_alerts (project_id, month, max_usd, level, at) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![project, month, max_usd, level, now],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// The spent budget that holds `project`'s previews asleep now (`budget_action: "sleep"`), if
    /// one does: every node reads it here, whichever node began it.
    pub fn budget_sleep(&self, project: &str) -> Result<Option<BudgetSleep>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT month, max_usd, at, told FROM budget_sleeps WHERE project_id = ? AND lifted_at IS NULL ORDER BY month DESC LIMIT 1", [project], |r| {
                Ok(BudgetSleep { month: r.get(0)?, max_usd: r.get(1)?, at: r.get(2)?, told: r.get::<_, i64>(3)? != 0 })
            })
            .optional()
        })?)
    }

    /// `project`'s budget of `max_usd` is spent this `month`: its previews are held asleep from
    /// now. `true` for the one write that began it (a month has one row: begun again after a
    /// raise, it keeps whether its people were told).
    pub fn begin_budget_sleep(&self, project: &str, month: i64, max_usd: f64) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let begun = c.execute(
                "INSERT INTO budget_sleeps (project_id, month, max_usd, at) VALUES (?, ?, ?, ?) \
                 ON CONFLICT (project_id, month) DO UPDATE SET max_usd = excluded.max_usd, at = excluded.at, lifted_at = NULL WHERE budget_sleeps.lifted_at IS NOT NULL",
                params![project, month, max_usd, now],
            )?;
            Ok::<_, Error>(begun > 0)
        })
    }

    /// The hold of `month` ends (the budget raised, the rule turned off, a new month). `true` for
    /// the one write that ended it: what says so says it once.
    pub fn lift_budget_sleep(&self, project: &str, month: i64) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE budget_sleeps SET lifted_at = ? WHERE project_id = ? AND month = ? AND lifted_at IS NULL", params![now, project, month])? > 0))
    }

    /// The project's owners and admins were told of `month`'s hold (after they were: a crash
    /// tells them again, never not at all).
    pub fn set_budget_sleep_told(&self, project: &str, month: i64) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE budget_sleeps SET told = 1 WHERE project_id = ? AND month = ?", params![project, month])?;
            Ok::<_, Error>(())
        })
    }

    /// The columns masked by default (`kind:parent`, column) `project` was told of.
    pub fn noticed_masks(&self, project: &str) -> Result<std::collections::BTreeSet<(String, String)>> {
        Ok(self.db.read(|c| {
            let mut q = c.prepare("SELECT resource, col FROM masking_notices WHERE project_id = ?")?;
            let rows = q.query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()
        })?)
    }

    /// Record that `project` was told of `columns` (after it was: a crash repeats one, never
    /// loses one).
    pub fn set_noticed_masks(&self, project: &str, columns: &[crate::MaskedByDefault]) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            for m in columns {
                c.execute("INSERT INTO masking_notices (project_id, resource, col, at) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING", params![project, m.resource, m.column, now])?;
            }
            Ok::<_, Error>(())
        })
    }

    /// A service's deploy fingerprint (what it was deployed with: variables, access).
    pub fn service_config(&self, id: &str, name: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT config FROM services WHERE preview_id = ? AND name = ?", [id, name], |r| r.get::<_, Option<String>>(0)).optional())?.flatten())
    }

    /// What a service ran when its pages were last taken (its revision, what it's deployed with,
    /// the data's last reset): the same again means its pages can't have changed.
    pub fn service_shot_key(&self, id: &str, name: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT shot_key FROM services WHERE preview_id = ? AND name = ?", [id, name], |r| r.get::<_, Option<String>>(0)).optional())?.flatten())
    }

    pub fn set_service_shot_key(&self, id: &str, name: &str, key: &str) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE services SET shot_key = ? WHERE preview_id = ? AND name = ?", params![key, id, name]).map(drop))?;
        Ok(())
    }

    /// A page as it was last kept (its picture, what went wrong while it loaded, its checks), to
    /// keep again at a new head.
    /// The story pages a preview keeps (`story:<id>` and `story:<id>@<browser>`), by key.
    pub fn story_keys(&self, id: &str) -> Result<Vec<String>> {
        Ok(self.db.read(|c| c.query("SELECT path FROM page_shots WHERE preview_id = ? AND path LIKE 'story:%' ORDER BY path", [id], |r| r.get(0)))?)
    }

    /// The stories kept from the last run that took them (`story:<id>` pages).
    pub fn kept_story_pages(&self, id: &str) -> Result<Vec<crate::ports::PageShot>> {
        let paths: Vec<String> = self.db.read(|c| c.query("SELECT path FROM page_shots WHERE preview_id = ? AND path LIKE 'story:%' ORDER BY path", [id], |r| r.get(0)))?;
        Ok(paths.iter().filter_map(|p| self.kept_page(id, p).ok().flatten()).collect())
    }

    pub fn kept_page(&self, id: &str, path: &str) -> Result<Option<crate::ports::PageShot>> {
        use base64::Engine as _;
        let row: Option<(String, i64, Option<String>)> = self.db.read(|c| c.query_row("SELECT png, errors, report FROM page_shots WHERE preview_id = ? AND path = ?", [id, path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?;
        Ok(row.and_then(|(b64, errors, report)| {
            let png = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
            let report = report.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default();
            Some(crate::ports::PageShot { path: path.to_string(), png, errors: errors.max(0) as u32, report })
        }))
    }

    /// The revision a service last passed its health check at.
    pub fn healthy(&self, id: &str, name: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT healthy FROM services WHERE preview_id = ? AND name = ?", [id, name], |r| r.get::<_, Option<String>>(0)).optional())?.flatten())
    }

    pub fn set_healthy(&self, id: &str, name: &str, revision: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE services SET healthy = ? WHERE preview_id = ? AND name = ?", params![revision, id, name])?;
            Ok::<_, Error>(())
        })
    }

    pub fn set_service_skew(&self, id: &str, name: &str, on: bool) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE services SET skew = ? WHERE preview_id = ? AND name = ?", params![on as i64, id, name])?;
            Ok::<_, Error>(())
        })
    }

    /// A service with skew protection on: the revision its host serves, and whether `asked` is
    /// one of its earlier pushes a request may still reach (kept, and replaced less than
    /// [`SKEW_WINDOW_MS`] ago). `None` when it's off.
    pub fn skew(&self, id: &str, name: &str, asked: Option<&str>) -> Result<Option<(String, bool)>> {
        let since = self.now_ms()? - SKEW_WINDOW_MS;
        self.db.read(|c| {
            let current = c
                .query_row("SELECT revision FROM services WHERE preview_id = ? AND name = ? AND skew = 1 AND revision IS NOT NULL AND revision <> ''", params![id, name], |r| r.get::<_, String>(0))
                .optional()?;
            let Some(current) = current else { return Ok::<_, Error>(None) };
            let earlier = match asked {
                Some(a) if a != current => c.query_row("SELECT 1 FROM pinned WHERE preview_id = ? AND service = ? AND revision = ? AND at >= ?", params![id, name, a, since], |_| Ok(())).optional()?.is_some(),
                _ => false,
            };
            Ok(Some((current, earlier)))
        })
    }

    pub fn set_service_config(&self, id: &str, name: &str, config: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE services SET config = ? WHERE preview_id = ? AND name = ?", params![config, id, name])?;
            Ok::<_, Error>(())
        })
    }

    /// Who last saved the project's preview rules, when it was a person or their token (the
    /// operator is no one's: `None`): whom a preview's placeholders are made by.
    pub fn set_rules_maker(&self, project: &str, by: Option<&str>) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            match by {
                Some(b) => c.execute("INSERT INTO rules_makers (project_id, by, at) VALUES (?, ?, ?) ON CONFLICT (project_id) DO UPDATE SET by = excluded.by, at = excluded.at", params![project, b, now])?,
                None => c.execute("DELETE FROM rules_makers WHERE project_id = ?", [project])?,
            };
            Ok::<_, Error>(())
        })
    }

    pub fn rules_maker(&self, project: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT by FROM rules_makers WHERE project_id = ?", [project], |r| r.get(0)).optional())?)
    }

    /// Each of a project's references with who wrote it: `(scope, name, reference, by)`. A rule's
    /// scope is `env` or an `env_for` pattern; a preview's own variable's is `preview:<id>`.
    pub fn env_ref_writers(&self, project: &str) -> Result<Vec<(String, String, String, String)>> {
        Ok(self.db.read(|c| c.query("SELECT scope, name, reference, by FROM env_refs WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?)
    }

    /// Who set a preview's own variable to a reference (`Some((reference, by))`), or that it isn't
    /// one any more (`None`).
    pub fn set_var_ref(&self, project: &str, preview: &str, name: &str, set: Option<(&str, &str)>) -> Result<()> {
        let now = self.now_ms()?;
        let scope = format!("preview:{preview}");
        self.db.write(|c| {
            match set {
                Some((reference, by)) => c.execute(
                    "INSERT INTO env_refs (project_id, scope, name, reference, by, at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (project_id, scope, name) DO UPDATE SET reference = excluded.reference, by = excluded.by, at = excluded.at",
                    params![project, scope, name, reference, by, now],
                )?,
                None => c.execute("DELETE FROM env_refs WHERE project_id = ? AND scope = ? AND name = ?", params![project, scope, name])?,
            };
            Ok::<_, Error>(())
        })
    }

    /// Who wrote each of a project's rules' references (`(scope, name, reference)`): one kept as
    /// it was keeps its writer, a new or changed one is `by`'s, one gone goes.
    pub fn set_env_refs(&self, project: &str, refs: &[(String, String, String)], by: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            // The rules' own: a preview's variables' references are their setters' (`set_var_ref`).
            let kept: Vec<(String, String, String)> = c.query("SELECT scope, name, reference FROM env_refs WHERE project_id = ? AND scope NOT LIKE 'preview:%'", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            for k in kept.iter().filter(|k| !refs.contains(k)) {
                c.execute("DELETE FROM env_refs WHERE project_id = ? AND scope = ? AND name = ?", params![project, k.0, k.1])?;
            }
            for (scope, name, reference) in refs.iter().filter(|r| !kept.contains(r)) {
                c.execute(
                    "INSERT INTO env_refs (project_id, scope, name, reference, by, at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (project_id, scope, name) DO UPDATE SET reference = excluded.reference, by = excluded.by, at = excluded.at",
                    params![project, scope, name, reference, by, now],
                )?;
            }
            Ok::<_, Error>(())
        })
    }

    pub fn put_settings(&self, project: &str, s: &Settings) -> Result<Settings> {
        s.check()?;
        // Its pasted values sealed (a reference stays as it is); refused without a key.
        let json = serde_json::to_string(&self.rules_values(project, s.clone(), false)?).expect("JSON");
        let now = self.now_ms()?;
        self.db.write(|c| {
            let before: Option<String> = c.query_row("SELECT json FROM settings WHERE project_id = ?", [project], |r| r.get(0)).optional()?;
            // Rules this server can't read are never replaced by ones nobody compared with them.
            let before = before.map(|j| parse_rules(project, &j)).transpose()?.unwrap_or_default();
            c.execute(
                "INSERT INTO settings (project_id, json, updated_at, egress_watch) VALUES (?, ?, ?, ?) \
                 ON CONFLICT (project_id) DO UPDATE SET json = excluded.json, updated_at = excluded.updated_at, egress_watch = excluded.egress_watch",
                params![project, json, now, egress_watch_of(s) as i64],
            )?;
            // Sessions kept without a note: none once the rule is off, none past its days.
            if !s.sessions.on {
                c.execute("DELETE FROM sessions WHERE project_id = ?", [project])?;
            } else if s.sessions.days < before.sessions.days {
                c.execute("DELETE FROM sessions WHERE project_id = ? AND at <= ?", params![project, now - days_ms(s.sessions.days)])?;
            }
            prune_replay_assets(c, Pruned::Project(project))?;
            // A change of who may open its previews ends every signed-in visitor's session.
            if before.access != s.access {
                c.execute("DELETE FROM visit_sessions WHERE project_id = ?", [project])?;
                c.execute("DELETE FROM visit_tickets WHERE project_id = ?", [project])?;
            }
            // Leaving link access retires every link handed out: back on `link`, its previews
            // have new ones.
            if before.access == crate::settings::Access::Link && s.access != crate::settings::Access::Link {
                for id in c.query("SELECT id FROM previews WHERE project_id = ?", [project], |r| r.get::<_, String>(0))? {
                    c.execute("UPDATE previews SET token = ? WHERE id = ?", params![new_token(), id])?;
                }
            }
            Ok::<_, Error>(())
        })?;
        Ok(s.clone())
    }

    pub fn delete_settings(&self, project: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM settings WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM bypass WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM hooks WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM flows WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM flow_log WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM flow_coverage WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM flow_recordings WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM session_filters WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM project_domains WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM git_skips WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM budget_alerts WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM budget_sleeps WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM masking_notices WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM visit_sessions WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM visit_tickets WHERE project_id = ?", [project])?;
            c.execute("DELETE FROM discover_wanted WHERE project_id = ?", [project])?;
            Ok::<_, Error>(())
        })
    }

    // ── previews ──

    /// Make a preview, or return the one the change already has. The slug is `<key>-<project>`
    /// (cut to [`SLUG_MAX`]), with the id's end added when that's taken.
    pub fn create(&self, n: &New) -> Result<(Row, bool)> {
        let id = crate::new_id();
        let now = self.now_ms()?;
        let base = crate::label_part(&format!("{}-{}", n.key, n.project_name), SLUG_MAX);
        let base = if base.is_empty() { crate::label_part(&id, SLUG_MAX) } else { base };
        let made = self.db.write(|c| {
            if let Some(change) = &n.change_id
                && let Some(existing) = c.query_row(&format!("SELECT {COLUMNS} FROM previews WHERE change_id = ?"), [change], row).optional()?
            {
                return Ok((existing, false));
            }
            let mut slug = base.clone();
            if slug_taken(c, &slug)? {
                let tail = &id[id.len() - 4..];
                slug = format!("{}-{tail}", crate::label_part(&base, SLUG_MAX - 5));
                if slug_taken(c, &slug)? {
                    slug = crate::label_part(&id, SLUG_MAX);
                }
            }
            c.execute(
                &format!("INSERT INTO previews ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, NULL, 0, 0, 0, NULL, NULL, ?, ?, ?, ?, ?, 0, NULL, NULL)"),
                params![
                    id,
                    n.project_id,
                    slug,
                    n.repo,
                    n.change_id,
                    n.branch,
                    n.number,
                    n.title,
                    n.github_pr,
                    n.head,
                    n.trusted as i64,
                    n.state.as_str(),
                    now,
                    n.expires_at,
                    n.created_by,
                    now,
                    now
                ],
            )?;
            c.execute("UPDATE previews SET token = ? WHERE id = ?", params![new_token(), id])?;
            append(c, &id, now, "preview created")?;
            emit(c, now, "created", &n.project_id, &id, n.change_id.as_deref(), &serde_json::json!({ "head": n.head }))?;
            let r = c.query_row(&format!("SELECT {COLUMNS} FROM previews WHERE id = ?"), [&id], row)?;
            Ok((r, true))
        });
        self.events_written();
        made
    }

    pub fn row(&self, id: &str) -> Result<Row> {
        self.db
            .read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM previews WHERE id = ?"), [id], row).optional())?
            .ok_or_else(|| Error::NotFound(format!("no preview {id}")))
    }

    /// Which of `ids` are previews (200 a read).
    pub fn exist(&self, ids: &[String]) -> Result<std::collections::HashSet<String>> {
        let mut out = std::collections::HashSet::new();
        for chunk in ids.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            out.extend(self.db.read(|c| c.query(&format!("SELECT id FROM previews WHERE id IN ({marks})"), chunk, |r| r.get::<_, String>(0)))?);
        }
        Ok(out)
    }

    pub fn row_by_change(&self, change: &str) -> Result<Option<Row>> {
        Ok(self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM previews WHERE change_id = ?"), [change], row).optional())?)
    }

    /// Every preview of `project` (all projects with `None`), newest first.
    pub fn rows(&self, project: Option<&str>) -> Result<Vec<Row>> {
        Ok(self.db.read(|c| match project {
            Some(p) => c.query(&format!("SELECT {COLUMNS} FROM previews WHERE project_id = ? ORDER BY created_at DESC, id"), [p], row),
            None => c.query(&format!("SELECT {COLUMNS} FROM previews ORDER BY created_at DESC, id"), (), row),
        })?)
    }

    /// The previews a pass converges: those whose `next_at` has come, newest first (read by
    /// `previews_next_at`, so a pass with nothing due reads no row).
    pub fn due_rows(&self, now: i64) -> Result<Vec<Row>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM previews WHERE next_at <= ? ORDER BY created_at DESC, id"), params![now], row))?)
    }

    /// Ask the node that discovers to look at `projects` on its next pass (a node that heard of a
    /// change to them and doesn't discover itself); [`DISCOVER_ALL`] asks for every project.
    pub fn want_discovery(&self, projects: &[String]) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            for p in projects {
                c.execute("INSERT INTO discover_wanted (project_id, at) VALUES (?, ?) ON CONFLICT (project_id) DO NOTHING", params![p, now])?;
            }
            Ok::<_, Error>(())
        })
    }

    /// The projects other nodes asked to be discovered, each handed out once: taken before they're
    /// discovered, so one asked for again meanwhile is discovered again. One read when there are
    /// none.
    pub fn take_discovery_wanted(&self) -> Result<Vec<String>> {
        let any: Vec<String> = self.db.read(|c| c.query("SELECT project_id FROM discover_wanted LIMIT 1", (), |r| r.get(0)))?;
        if any.is_empty() {
            return Ok(any);
        }
        self.db.write(|c| {
            let wanted: Vec<String> = c.query("SELECT project_id FROM discover_wanted ORDER BY project_id", (), |r| r.get(0))?;
            for p in &wanted {
                c.execute("DELETE FROM discover_wanted WHERE project_id = ?", [p])?;
            }
            Ok::<_, Error>(wanted)
        })
    }

    /// Change a preview's row in one write. `f` gets the row as stored and edits it; the edit is
    /// stored (with `updated_at`) unless it's unchanged. Returns the stored row.
    pub fn update(&self, id: &str, mut f: impl FnMut(&mut Row)) -> Result<Row> {
        let now = self.now_ms()?;
        let mut emitted = false;
        let updated = self.db.write(|c| {
            emitted = false;
            let old = c.query_row(&format!("SELECT {COLUMNS} FROM previews WHERE id = ?"), [id], row).optional()?;
            let Some(old) = old else { return Err(Error::NotFound(format!("no preview {id}"))) };
            let mut new = old.clone();
            f(&mut new);
            // One that's going has no TTL left to end.
            if new.desired == Desired::Deleted {
                new.discover_at = None;
            }
            if new == old {
                return Ok(old);
            }
            // When it's next due alone is the engine's bookkeeping, not a change to the preview.
            if (Row { discover_at: old.discover_at, ..new.clone() }) != old {
                new.updated_at = now;
            }
            if new.next_at == 0 {
                new.generation = old.generation + 1;
            }
            c.execute(
                "UPDATE previews SET title = ?, head = ?, trusted = ?, github_pr = ?, desired = ?, state = ?, error = ?, attempts = ?, next_at = ?, \
                 asleep = ?, reset_requested = ?, last_reset_at = ?, last_active_at = ?, expires_at = ?, updated_at = ?, generation = ?, runs = ?, discover_at = ? WHERE id = ?",
                params![
                    new.title,
                    new.head,
                    new.trusted as i64,
                    new.github_pr,
                    if new.desired == Desired::Deleted { "deleted" } else { "active" },
                    new.state.as_str(),
                    new.error,
                    new.attempts,
                    new.next_at,
                    new.asleep as i64,
                    json_list(&new.reset_requested),
                    new.last_reset_at,
                    new.last_active_at,
                    new.expires_at,
                    new.updated_at,
                    new.generation,
                    new.runs,
                    new.discover_at,
                    id
                ],
            )?;
            // What a follower of the events hears: up (ready, or asleep once up) after a push or a
            // first deploy, never a sleeping preview waking; failed, once until it moves.
            let kind = match (old.state, new.state) {
                (State::Creating | State::Updating, State::Ready | State::Sleeping) => Some("ready"),
                (o, State::Failed) if o != State::Failed => Some("failed"),
                _ => None,
            };
            if let Some(kind) = kind {
                emit(c, now, kind, &new.project_id, id, new.change_id.as_deref(), &serde_json::json!({ "head": new.head }))?;
                emitted = true;
            }
            Ok(new)
        });
        if emitted {
            self.events_written();
        }
        updated
    }

    /// Note that the preview was used (a request, a push) without a write per request: only
    /// when the stored time is a minute old.
    pub fn touch(&self, id: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute("UPDATE previews SET last_active_at = ?, idled = 0 WHERE id = ? AND last_active_at < ?", params![now, id, now - 60_000])?;
            Ok::<_, Error>(())
        })
    }

    /// Remove a preview's rows (after its branches and services are gone).
    pub fn remove(&self, id: &str) -> Result<()> {
        let now = self.now_ms()?;
        let removed = self.db.write(|c| {
            let gone = c.query_row("SELECT project_id, change_id, head FROM previews WHERE id = ?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?))).optional()?;
            if let Some((project, change, head)) = gone {
                emit(c, now, "deleted", &project, id, change.as_deref(), &serde_json::json!({ "head": head }))?;
            }
            for t in ["resources", "services", "pinned", "pinned_data", "restore_points", "shares", "guest_notes", "note_tells", "visit_tickets", "visit_sessions", "browser_runs", "visits", "activity", "replay_writes", "screenshots", "page_shots", "visual_page_accepts", "visual_page_refusals", "mail", "resolved_notes", "note_work", "note_assign", "sign_offs", "sign_off_named", "base_history", "leases", "note_crops", "own_screens", "note_requests", "note_recordings", "sessions", "replay_asset_uses", "replay_assets", "replay_asset_keys", "replay_asset_skips", "note_drafts", "own_notes", "page_uploads", "git_pulls", "git_reports", "runtime_facts", "gone_pushes", "run_usage", "service_spend", "kept_output", "previews"] {
                let col = if t == "previews" { "id" } else { "preview_id" };
                c.execute(&format!("DELETE FROM {t} WHERE {col} = ?"), [id])?;
            }
            // Its own variables' references' setters.
            c.execute("DELETE FROM env_refs WHERE scope = ?", [format!("preview:{id}")])?;
            Ok::<_, Error>(())
        });
        self.events_written();
        removed
    }

    /// The events after `after`, oldest first, at most `limit` (`GET /v1/previews/events`).
    pub fn events(&self, after: i64, limit: usize) -> Result<Vec<crate::Event>> {
        Ok(self.db.read(|c| {
            c.query(
                "SELECT seq, at, kind, project_id, preview_id, change_id, data FROM events WHERE seq > ? ORDER BY seq LIMIT ?",
                params![after, limit as i64],
                |r| {
                    let data: String = r.get(6)?;
                    Ok(crate::Event { seq: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, project: r.get(3)?, preview: r.get(4)?, change: r.get(5)?, data: serde_json::from_str(&data).unwrap_or_default() })
                },
            )
        })?)
    }

    /// Record `kind` for preview `id` at `head` unless it's recorded already (`visual_change`:
    /// once a head, however often it's reported).
    pub fn emit_once(&self, id: &str, kind: &str, head: &str) -> Result<()> {
        let now = self.now_ms()?;
        let data = serde_json::json!({ "head": head });
        self.db.write(|c| {
            let Some((project, change)) = c.query_row("SELECT project_id, change_id FROM previews WHERE id = ?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).optional()? else { return Ok(()) };
            let had: Option<i64> = c.query_row("SELECT seq FROM events WHERE preview_id = ? AND kind = ? AND data = ?", params![id, kind, data.to_string()], |r| r.get(0)).optional()?;
            if had.is_none() {
                emit(c, now, kind, &project, id, change.as_deref(), &data)?;
            }
            Ok::<_, Error>(())
        })?;
        self.events_written();
        Ok(())
    }

    /// Wake [`Store::wait_events`]' followers on this node (a hint: they read the events again).
    fn events_written(&self) {
        self.events_tick.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// The events after `after` of the projects the caller `sees`, as [`Store::events`], waiting
    /// up to `wait` for one when there's none yet, and where to ask from again (the newest seq
    /// read, past the events the caller doesn't see): woken by a write on this node, and reading
    /// again every [`EVENTS_RECHECK`] for another node's (a fleet shares one database). Another
    /// project's event never ends the wait: its followers aren't told when others' previews
    /// change, and don't ask again at once on a busy node. Empty after `wait`.
    pub async fn wait_events(self: &std::sync::Arc<Self>, after: i64, limit: usize, wait: std::time::Duration, sees: impl Fn(&str) -> bool) -> Result<(Vec<crate::Event>, i64)> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut woken = self.events_tick.subscribe();
        let mut next = after;
        loop {
            woken.borrow_and_update();
            let me = self.clone();
            let got = tokio::task::spawn_blocking(move || me.events(next, limit)).await.map_err(|e| Error::Internal(e.to_string()))??;
            let full = got.len() >= limit;
            next = got.last().map_or(next, |x| x.seq);
            let seen: Vec<crate::Event> = got.into_iter().filter(|x| sees(&x.project)).collect();
            let now = tokio::time::Instant::now();
            if !seen.is_empty() || now >= deadline {
                return Ok((seen, next));
            }
            // A full page of others' events: there may be more to read already.
            if !full {
                let _ = tokio::time::timeout((deadline - now).min(EVENTS_RECHECK), woken.changed()).await;
            }
        }
    }

    /// The newest event's seq (0 for none): where a follower that wants only what comes next
    /// starts.
    pub fn latest_event(&self) -> Result<i64> {
        Ok(self.db.read(|c| c.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", (), |r| r.get(0)))?)
    }

    /// A change's preview was deleted while the change stays open (its TTL ran out, or someone
    /// deleted it): no new one until the change's head moves.
    pub fn dismiss(&self, change: &str, head: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO dismissed (change_id, head, at) VALUES (?, ?, ?) ON CONFLICT (change_id) DO UPDATE SET head = excluded.head, at = excluded.at",
                params![change, head, now],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// Whether a change's preview was dismissed at this head.
    pub fn dismissed(&self, change: &str, head: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT 1 FROM dismissed WHERE change_id = ? AND head = ?", [change, head], |_| Ok(())).optional())?.is_some())
    }

    /// Forget dismissals of changes that are gone (landed, closed or deleted).
    pub fn undismiss(&self, change: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM dismissed WHERE change_id = ?", [change])?;
            Ok::<_, Error>(())
        })
    }

    pub fn log(&self, id: &str, message: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            append(c, id, now, message)?;
            Ok::<_, Error>(())
        })
    }

    /// A start's or a job's output (`what`: `service:<name>`, `release`, `seed`, `rehearsal`,
    /// `teardown`), masked by the caller as its logs are, kept for `head` and `attempt` (the same
    /// one again replaces it): its end, [`KEPT_OUTPUT_BYTES`] at most, for the newest
    /// [`KEPT_HEADS`] heads and each head's newest [`KEPT_ATTEMPTS`] attempts. It goes with its
    /// preview (`cut`: the caller cut its start already).
    #[allow(clippy::too_many_arguments)]
    pub fn keep_output(&self, id: &str, head: &str, attempt: i64, what: &str, ok: bool, cut: bool, text: &str) -> Result<()> {
        let (text, cut_here) = output_end(text);
        let cut = cut || cut_here;
        let now = self.now_ms()?;
        self.db.write(|c| {
            // A preview removed meanwhile keeps nothing.
            if c.query_row("SELECT id FROM previews WHERE id = ?", [id], |r| r.get::<_, String>(0)).optional()?.is_none() {
                return Ok(());
            }
            // Later than any it keeps, whatever the clock: which heads are the newest.
            let last: Option<i64> = c.query_row("SELECT MAX(at) FROM kept_output WHERE preview_id = ?", [id], |r| r.get(0))?;
            let now = last.map_or(now, |l| now.max(l + 1));
            c.execute(
                "INSERT INTO kept_output (preview_id, head, attempt, what, at, ok, cut, text) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, head, attempt, what) DO UPDATE SET at = excluded.at, ok = excluded.ok, cut = excluded.cut, text = excluded.text",
                params![id, head, attempt, what, now, ok as i64, cut as i64, text],
            )?;
            let heads: Vec<String> = c.query("SELECT head FROM kept_output WHERE preview_id = ? GROUP BY head ORDER BY MAX(at) DESC", [id], |r| r.get(0))?;
            for old in heads.iter().skip(KEPT_HEADS) {
                c.execute("DELETE FROM kept_output WHERE preview_id = ? AND head = ?", [id, old.as_str()])?;
            }
            let attempts: Vec<i64> = c.query("SELECT DISTINCT attempt FROM kept_output WHERE preview_id = ? AND head = ? ORDER BY attempt DESC", [id, head], |r| r.get(0))?;
            for old in attempts.iter().skip(KEPT_ATTEMPTS) {
                c.execute("DELETE FROM kept_output WHERE preview_id = ? AND head = ? AND attempt = ?", params![id, head, old])?;
            }
            Ok::<_, Error>(())
        })
    }

    /// What the preview keeps of its starts' and jobs' output, newest first (without the text).
    pub fn kept_outputs(&self, id: &str) -> Result<Vec<crate::KeptOutput>> {
        Ok(self.db.read(|c| {
            c.query(
                "SELECT head, attempt, what, at, ok, cut, CAST(LENGTH(text) AS BIGINT) FROM kept_output WHERE preview_id = ? ORDER BY at DESC, attempt DESC, what",
                [id],
                |r| Ok(crate::KeptOutput { head: r.get(0)?, attempt: r.get(1)?, what: r.get(2)?, at: r.get(3)?, ok: r.get::<_, i64>(4)? != 0, cut: r.get::<_, i64>(5)? != 0, chars: r.get(6)? }),
            )
        })?)
    }

    /// One kept output and its text: `attempt` the head's newest with `what` when not given.
    pub fn kept_output(&self, id: &str, head: &str, attempt: Option<i64>, what: &str) -> Result<Option<(crate::KeptOutput, String)>> {
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT head, attempt, what, at, ok, cut, CAST(LENGTH(text) AS BIGINT), text FROM kept_output WHERE preview_id = ? AND head = ? AND what = ? \
                 AND (CAST(? AS BIGINT) IS NULL OR attempt = ?) ORDER BY attempt DESC LIMIT 1",
                params![id, head, what, attempt, attempt],
                |r| Ok((crate::KeptOutput { head: r.get(0)?, attempt: r.get(1)?, what: r.get(2)?, at: r.get(3)?, ok: r.get::<_, i64>(4)? != 0, cut: r.get::<_, i64>(5)? != 0, chars: r.get(6)? }, r.get(7)?)),
            )
            .optional()
        })?)
    }

    pub fn activity(&self, id: &str) -> Result<Vec<Activity>> {
        Ok(self.db.read(|c| {
            c.query("SELECT at, message FROM activity WHERE preview_id = ? ORDER BY seq DESC", [id], |r| Ok(Activity { at: r.get(0)?, message: r.get(1)? }))
        })?)
    }

    // ── resources ──

    /// `kept` sealed at rest with ROLL_SECRET_KEY where this node has it (an unsealed previews
    /// database then holds none of the products' credentials); plain without a key, as before.
    fn seal_kept(&self, aad: &str, kept: &Option<String>) -> Option<String> {
        match (kept, self.sealer.get()) {
            (Some(v), Some(s)) if !v.starts_with("v1:") => Some(s.seal(aad, v)),
            _ => kept.clone(),
        }
    }

    /// `kept` as stored: sealed (`v1:…`, bound to its row), or plain from before it was sealed
    /// (sealed again at its row's next write). Sealed without this node having the key is an
    /// error: a service started without it would fail later and less plainly.
    fn open_kept(&self, aad: &str, kept: Option<String>) -> Result<Option<String>> {
        match kept {
            Some(v) if v.starts_with("v1:") => {
                let s = self.sealer.get().ok_or_else(|| Error::Internal("a branch's credentials are sealed with ROLL_SECRET_KEY, which this node doesn't have".into()))?;
                Ok(Some(s.open(aad, &v).ok_or_else(|| Error::Internal("a branch's credentials don't open with this ROLL_SECRET_KEY".into()))?))
            }
            v => Ok(v),
        }
    }

    fn opened(&self, id: &str, rows: Vec<ResourceRow>) -> Result<Vec<ResourceRow>> {
        rows.into_iter()
            .map(|mut r| {
                r.kept = self.open_kept(&kept_aad(id, r.kind, &r.parent, ""), r.kept.take())?;
                Ok(r)
            })
            .collect()
    }

    pub fn resources(&self, id: &str) -> Result<Vec<ResourceRow>> {
        let rows = self.db.read(|c| c.query(&format!("SELECT {RESOURCE_COLUMNS} FROM resources WHERE preview_id = ? ORDER BY kind, parent"), [id], resource_row))?;
        self.opened(id, rows)
    }

    /// Make the preview's resource rows `wanted`: add the missing ones (pending), keep the rest.
    /// Returns the rows no longer wanted, which the engine deletes before [`Store::drop_resource`].
    pub fn want_resources(&self, id: &str, wanted: &[(Kind, String, Mode)]) -> Result<Vec<ResourceRow>> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            for (kind, parent, mode) in wanted {
                c.execute(
                    "INSERT INTO resources (preview_id, kind, parent, mode, ref, state, error, bytes, usd_month, usd_hour, spent_usd, kept, updated_at) \
                     VALUES (?, ?, ?, ?, NULL, 'pending', NULL, 0, 0, 0, 0, NULL, ?) ON CONFLICT (preview_id, kind, parent) DO NOTHING",
                    params![id, kind.as_str(), parent, mode.as_str(), now],
                )?;
            }
            let all = c.query(&format!("SELECT {RESOURCE_COLUMNS} FROM resources WHERE preview_id = ?"), [id], resource_row)?;
            self.opened(id, all.into_iter().filter(|r| !wanted.iter().any(|(k, p, _)| *k == r.kind && *p == r.parent)).collect())
        })
    }

    pub fn set_resource(&self, id: &str, kind: Kind, parent: &str, f: impl Fn(&mut ResourceRow)) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let old = c
                .query_row(&format!("SELECT {RESOURCE_COLUMNS} FROM resources WHERE preview_id = ? AND kind = ? AND parent = ?"), params![id, kind.as_str(), parent], resource_row)
                .optional()?;
            let Some(mut old) = old else { return Ok(()) };
            let aad = kept_aad(id, kind, parent, "");
            let stored = old.kept.clone();
            old.kept = self.open_kept(&aad, old.kept.take())?;
            let mut r = old.clone();
            f(&mut r);
            if r != old {
                let kept = if r.kept == old.kept { stored.clone() } else { self.seal_kept(&aad, &r.kept) };
                c.execute(
                    "UPDATE resources SET mode = ?, ref = ?, state = ?, error = ?, bytes = ?, usd_month = ?, usd_hour = ?, spent_usd = ?, kept = ?, updated_at = ? \
                     WHERE preview_id = ? AND kind = ? AND parent = ?",
                    params![r.mode.as_str(), r.r#ref, r.state.as_str(), r.error, r.bytes, r.usd_month, r.usd_hour, r.spent_usd, kept, now, id, kind.as_str(), parent],
                )?;
            }
            Ok::<_, Error>(())
        })
    }

    pub fn drop_resource(&self, id: &str, kind: Kind, parent: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM resources WHERE preview_id = ? AND kind = ? AND parent = ?", params![id, kind.as_str(), parent])?;
            Ok::<_, Error>(())
        })
    }

    /// Which preview (and project) a branched resource belongs to. For scoped tokens: a rule
    /// limited to the `preview` environment matches exactly these.
    pub fn environment_of(&self, kind: &str, r#ref: &str) -> Result<Option<Environment>> {
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT p.id, p.project_id FROM resources r JOIN previews p ON p.id = r.preview_id WHERE r.kind = ? AND r.ref = ?",
                [kind, r#ref],
                |r| Ok(Environment { preview_id: r.get(0)?, project_id: r.get(1)? }),
            )
            .optional()
        })?)
    }

    // ── services ──

    pub fn services(&self, id: &str) -> Result<Vec<Service>> {
        Ok(self.services_with_time(id)?.into_iter().map(|(s, _)| s).collect())
    }

    /// The services that answer somewhere: every one but its workers. What a page, a link, a
    /// screenshot or a flow is of.
    pub fn web_services(&self, id: &str) -> Result<Vec<Service>> {
        Ok(self.services(id)?.into_iter().filter(|s| !s.worker).collect())
    }

    /// Web services first (by name), then workers: the first service is one that answers,
    /// whenever the preview has one.
    fn services_with_time(&self, id: &str) -> Result<Vec<(Service, i64)>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {SERVICE_COLUMNS} FROM services WHERE preview_id = ? ORDER BY worker, name"), [id], service_row))?)
    }

    /// Make sure `name` has a row with a host of its own (`<name>-<slug>`, the id's end added
    /// on a clash), and set the revision it should run. Returns the service.
    pub fn want_service(&self, id: &str, name: &str, repo: &str, revision: &str, memory_mb: u32, url: &dyn Fn(&str) -> String) -> Result<Service> {
        self.want(id, name, repo, revision, memory_mb, false, url)
    }

    /// The same for a worker (`roll.toml` `worker = true`): a row with no URL. Its host is only
    /// what its container is named after: no request is ever routed by it
    /// ([`Store::service_for_host`]).
    pub fn want_worker(&self, id: &str, name: &str, repo: &str, revision: &str, memory_mb: u32) -> Result<Service> {
        self.want(id, name, repo, revision, memory_mb, true, &|_| String::new())
    }

    #[allow(clippy::too_many_arguments)]
    fn want(&self, id: &str, name: &str, repo: &str, revision: &str, memory_mb: u32, worker: bool, url: &dyn Fn(&str) -> String) -> Result<Service> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let slug: String = c.query_row("SELECT slug FROM previews WHERE id = ?", [id], |r| r.get(0))?;
            let existing = c
                .query_row(&format!("SELECT {SERVICE_COLUMNS} FROM services WHERE preview_id = ? AND name = ?"), [id, name], service_row)
                .optional()?;
            if existing.is_none() {
                let mut host = crate::label_part(&format!("{name}-{slug}"), 63);
                if host_taken(c, &host)? {
                    host = format!("{}-{}", crate::label_part(&host, 58), &id[id.len() - 4..]);
                }
                c.execute(
                    "INSERT INTO services (preview_id, name, repo, host, url, revision, deployed, state, error, memory_mb, active_ms, updated_at, worker) \
                     VALUES (?, ?, ?, ?, ?, NULL, NULL, 'pending', NULL, ?, 0, ?, ?)",
                    params![id, name, repo, host, url(&host), memory_mb as i64, now, worker as i64],
                )?;
            }
            // A service that became a worker (or stopped being one) at this push: its URL goes
            // (or is made from the host it has).
            if let Some((was, _)) = existing.filter(|(s, _)| s.worker != worker) {
                c.execute("UPDATE services SET worker = ?, url = ? WHERE preview_id = ? AND name = ?", params![worker as i64, url(&was.host), id, name])?;
            }
            c.execute(
                "UPDATE services SET revision = ?, repo = ?, memory_mb = ?, updated_at = ? WHERE preview_id = ? AND name = ?",
                params![revision, repo, memory_mb as i64, now, id, name],
            )?;
            let (s, _) = c.query_row(&format!("SELECT {SERVICE_COLUMNS} FROM services WHERE preview_id = ? AND name = ?"), [id, name], service_row)?;
            Ok::<_, Error>(s)
        })
    }

    pub fn set_service(&self, id: &str, name: &str, state: ServiceState, deployed: Option<&str>, error: Option<&str>) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "UPDATE services SET state = ?, deployed = COALESCE(?, deployed), error = ?, updated_at = ? WHERE preview_id = ? AND name = ?",
                params![state.as_str(), deployed, error, now, id, name],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// A service's URL as its backend chose it (roll apps' own hostnames).
    pub fn set_service_url(&self, id: &str, name: &str, url: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE services SET url = ? WHERE preview_id = ? AND name = ?", params![url, id, name])?;
            Ok::<_, Error>(())
        })
    }

    /// A browser's or a job's container ran `ms` with `gib` of memory for the preview (a
    /// screenshot run, an agent's run, a seed): this month's, at the containers' rate.
    pub fn add_run_usage(&self, id: &str, gib: f64, ms: i64) -> Result<()> {
        let month = month_start(self.now_ms()?);
        let gib_ms = (gib.max(0.0) * ms.max(0) as f64).round() as i64;
        if gib_ms == 0 {
            return Ok(());
        }
        self.db.write(|c| {
            c.execute(
                "INSERT INTO run_usage (preview_id, month, gib_ms) VALUES (?, ?, ?) ON CONFLICT (preview_id, month) DO UPDATE SET gib_ms = run_usage.gib_ms + excluded.gib_ms",
                params![id, month, gib_ms],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// The GiB-milliseconds its runs used this month.
    fn run_usage_month(&self, id: &str) -> Result<i64> {
        let month = month_start(self.now_ms()?);
        Ok(self.db.read(|c| c.query_row("SELECT gib_ms FROM run_usage WHERE preview_id = ? AND month = ?", params![id, month], |r| r.get::<_, i64>(0)).optional())?.unwrap_or(0))
    }

    /// What roll apps says a service's environment cost this month, as read now.
    pub fn set_service_spend(&self, id: &str, name: &str, usd: f64) -> Result<()> {
        let month = month_start(self.now_ms()?);
        self.db.write(|c| {
            c.execute(
                "INSERT INTO service_spend (preview_id, name, month, usd) VALUES (?, ?, ?, ?) ON CONFLICT (preview_id, name, month) DO UPDATE SET usd = excluded.usd",
                params![id, name, month, usd.max(0.0)],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// Its roll apps services' bill this month.
    fn service_spend_month(&self, id: &str) -> Result<f64> {
        let month = month_start(self.now_ms()?);
        Ok(self.db.read(|c| c.query_row("SELECT COALESCE(SUM(usd), 0) FROM service_spend WHERE preview_id = ? AND month = ?", params![id, month], |r| r.get::<_, f64>(0)))?)
    }

    /// Add `ms` of running time to a service, this month's (a new month starts from zero).
    pub fn add_active(&self, id: &str, name: &str, ms: i64) -> Result<()> {
        let month = month_start(self.now_ms()?);
        self.db.write(|c| {
            c.execute(
                "UPDATE services SET active_ms = CASE WHEN active_month = ? THEN active_ms + ? ELSE ? END, active_month = ? WHERE preview_id = ? AND name = ?",
                params![month, ms, ms, month, id, name],
            )?;
            Ok::<_, Error>(())
        })
    }

    pub fn drop_service(&self, id: &str, name: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM services WHERE preview_id = ? AND name = ?", [id, name])?;
            Ok::<_, Error>(())
        })
    }

    /// The masked base of `kind:parent` for the rules `digest`: the newest one ready and made since
    /// `fresh_since` to branch from; else, if no converge is making one, a claim on making one now
    /// (its name), held until `now + hold_ms`; else nothing (another is making it).
    pub fn claim_mask_base(&self, kind: Kind, parent: &str, digest: &str, fresh_since: i64, hold_ms: i64) -> Result<BaseClaim> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let ready: Option<(String, String)> = c
                .query_row(
                    "SELECT name, ref FROM mask_bases WHERE kind = ? AND parent = ? AND digest = ? AND state = 'ready' AND made_at >= ? AND ref IS NOT NULL ORDER BY made_at DESC LIMIT 1",
                    params![kind.as_str(), parent, digest, fresh_since],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((name, r#ref)) = ready {
                return Ok(BaseClaim::Ready { name, r#ref });
            }
            let making: Option<String> = c.query_row("SELECT name FROM mask_bases WHERE kind = ? AND parent = ? AND digest = ? AND state = 'making' AND claim_until > ?", params![kind.as_str(), parent, digest, now], |r| r.get(0)).optional()?;
            if making.is_some() {
                return Ok(BaseClaim::Busy);
            }
            // A claim that lapsed (its converge died) is taken over under its own name: its
            // branch, if one was made, is found again by name.
            let lapsed: Option<String> = c.query_row("SELECT name FROM mask_bases WHERE kind = ? AND parent = ? AND digest = ? AND state = 'making' ORDER BY made_at DESC LIMIT 1", params![kind.as_str(), parent, digest], |r| r.get(0)).optional()?;
            let name = lapsed.unwrap_or_else(|| format!("{}{}-{}", crate::MASK_BASE_PREFIX, &digest[..digest.len().min(8)], now / 1000));
            c.execute(
                "INSERT INTO mask_bases (kind, parent, digest, name, ref, state, made_at, claim_until) VALUES (?, ?, ?, ?, NULL, 'making', ?, ?) ON CONFLICT (kind, parent, name) DO UPDATE SET claim_until = excluded.claim_until, made_at = excluded.made_at",
                params![kind.as_str(), parent, digest, name, now, now + hold_ms],
            )?;
            Ok(BaseClaim::Make { name })
        })
    }

    /// The masked base `name` is made and masked: previews branch from it from now on.
    pub fn mask_base_ready(&self, kind: Kind, parent: &str, name: &str, r#ref: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| c.execute("UPDATE mask_bases SET ref = ?, state = 'ready', made_at = ? WHERE kind = ? AND parent = ? AND name = ?", params![r#ref, now, kind.as_str(), parent, name]).map(|_| ()))?;
        Ok(())
    }

    /// Let go of the claim on making the masked base `name` (making it failed): the next
    /// converge takes it over under the same name (its half-made branch found again), and nobody
    /// waits on a claim nothing holds.
    pub fn release_mask_base(&self, kind: Kind, parent: &str, name: &str) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE mask_bases SET claim_until = 0 WHERE kind = ? AND parent = ? AND name = ? AND state = 'making'", params![kind.as_str(), parent, name]).map(|_| ()))?;
        Ok(())
    }

    /// Forget the masked base `name` (it was deleted).
    pub fn drop_mask_base(&self, kind: Kind, parent: &str, name: &str) -> Result<()> {
        self.db.write(|c| c.execute("DELETE FROM mask_bases WHERE kind = ? AND parent = ? AND name = ?", params![kind.as_str(), parent, name]).map(|_| ()))?;
        Ok(())
    }

    /// The masked bases of `kind:parent` that are no longer the one to branch from (an older one of
    /// the same rules, one past `fresh_since`, or one of rules no project has any more): (name,
    /// ref), each to delete once no branch comes from it.
    pub fn old_mask_bases(&self, kind: Kind, parent: &str, fresh_since: i64) -> Result<Vec<(String, String)>> {
        let rows: Vec<(String, String, Option<String>, String, i64)> = self.db.read(|c| {
            c.query("SELECT digest, name, ref, state, made_at FROM mask_bases WHERE kind = ? AND parent = ? ORDER BY made_at DESC", params![kind.as_str(), parent], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        })?;
        let current: std::collections::BTreeSet<String> = self
            .projects_masking(kind, parent)?
            .into_iter()
            .collect();
        let mut newest: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        Ok(rows
            .into_iter()
            .filter(|(digest, _, _, state, made_at)| {
                state == "ready" && !(current.contains(digest) && *made_at >= fresh_since && newest.insert(digest.clone()))
            })
            .filter_map(|(_, name, r#ref, _, _)| Some((name, r#ref?)))
            .collect())
    }

    /// The seeded base of `project` keyed `digest`: the newest ready one to branch from; else, if
    /// no converge is making one, a claim on making one now (a new name each time, so nothing a
    /// failed or lapsed one left is found again), held until `now + hold_ms`, for `branches`
    /// (their refs empty); else nothing (another is making it).
    #[allow(clippy::too_many_arguments)]
    pub fn claim_seed_base(&self, project: &str, digest: &str, lineage: &str, repo: &str, inputs: &str, branches: &[SeedBranch], hold_ms: i64) -> Result<SeedClaim> {
        let now = self.now_ms()?;
        let planned = serde_json::to_string(branches).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            let ready: Option<(String, String)> = c
                .query_row("SELECT name, branches FROM seed_bases WHERE project_id = ? AND digest = ? AND state = 'ready' ORDER BY made_at DESC LIMIT 1", params![project, digest], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((name, branches)) = ready {
                return Ok(SeedClaim::Ready { name, branches: serde_json::from_str(&branches).unwrap_or_default() });
            }
            let making: Option<String> = c.query_row("SELECT name FROM seed_bases WHERE project_id = ? AND digest = ? AND state = 'making' AND claim_until > ?", params![project, digest, now], |r| r.get(0)).optional()?;
            if making.is_some() {
                return Ok(SeedClaim::Busy);
            }
            let name = format!("{}{}-{now}", crate::SEED_BASE_PREFIX, &digest[..digest.len().min(8)]);
            c.execute(
                "INSERT INTO seed_bases (project_id, name, digest, lineage, repo, inputs, branches, state, made_at, claim_until) VALUES (?, ?, ?, ?, ?, ?, ?, 'making', ?, ?) ON CONFLICT (project_id, name) DO NOTHING",
                params![project, name, digest, lineage, repo, inputs, planned, now, now + hold_ms],
            )?;
            Ok(SeedClaim::Make { name })
        })
    }

    /// The seeded base `name` is made: previews whose seed inputs match branch from `branches`.
    pub fn seed_base_ready(&self, project: &str, name: &str, branches: &[SeedBranch]) -> Result<()> {
        let now = self.now_ms()?;
        let made = serde_json::to_string(branches).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| c.execute("UPDATE seed_bases SET branches = ?, state = 'ready', made_at = ? WHERE project_id = ? AND name = ?", params![made, now, project, name]).map(|_| ()))?;
        Ok(())
    }

    /// Let go of the claim on making the seeded base `name` (its seed failed): nobody waits on it,
    /// the next preview makes another, and the leader's sweep deletes what it left.
    pub fn release_seed_base(&self, project: &str, name: &str) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE seed_bases SET claim_until = 0 WHERE project_id = ? AND name = ? AND state = 'making'", params![project, name]).map(|_| ()))?;
        Ok(())
    }

    /// The seeded base `name` is being deleted: no preview branches from it any more.
    pub fn retire_seed_base(&self, project: &str, name: &str) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE seed_bases SET state = 'going', claim_until = 0 WHERE project_id = ? AND name = ?", params![project, name]).map(|_| ()))?;
        Ok(())
    }

    /// Forget the seeded base `name` (its branches were deleted).
    pub fn drop_seed_base(&self, project: &str, name: &str) -> Result<()> {
        self.db.write(|c| c.execute("DELETE FROM seed_bases WHERE project_id = ? AND name = ?", params![project, name]).map(|_| ()))?;
        Ok(())
    }

    /// Every seeded base (of `project`, or all), newest first.
    pub fn seed_bases(&self, project: Option<&str>) -> Result<Vec<SeedBaseRow>> {
        // A handful a project: read whole.
        let rows: Vec<SeedBaseRow> = self.db.read(|c| {
            c.query("SELECT project_id, name, lineage, repo, inputs, branches, state, made_at, claim_until FROM seed_bases ORDER BY made_at DESC", params![], |r| {
                Ok(SeedBaseRow {
                    project_id: r.get(0)?,
                    name: r.get(1)?,
                    lineage: r.get(2)?,
                    repo: r.get(3)?,
                    inputs: r.get(4)?,
                    branches: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                    ready: r.get::<_, String>(6)? == "ready",
                    made_at: r.get(7)?,
                    claim_until: r.get(8)?,
                })
            })
        })?;
        Ok(rows.into_iter().filter(|row| project.is_none_or(|p| p == row.project_id)).collect())
    }

    /// What the seeded base `name`'s branches hold now (the leader reads it).
    pub fn set_seed_base_usage(&self, project: &str, name: &str, bytes: i64, usd_month: f64) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE seed_bases SET bytes = ?, usd_month = ? WHERE project_id = ? AND name = ?", params![bytes, usd_month, project, name]).map(|_| ()))?;
        Ok(())
    }

    /// What `project`'s seeded bases hold: (bytes, a month asleep), counted in its usage with its
    /// previews' branches.
    pub fn seed_base_usage(&self, project: &str) -> Result<(i64, f64)> {
        let rows: Vec<(i64, f64)> = self.db.read(|c| c.query("SELECT bytes, usd_month FROM seed_bases WHERE project_id = ?", params![project], |r| Ok((r.get(0)?, r.get(1)?))))?;
        Ok(rows.into_iter().fold((0, 0.0), |(b, u), (x, y)| (b + x, u + y)))
    }

    /// Whether `r#ref` is `kind:parent`'s masked base to branch from now (a seeded base made on
    /// one that isn't any more is replaced by the next preview).
    pub fn mask_base_current(&self, kind: Kind, parent: &str, r#ref: &str, fresh_since: i64) -> Result<bool> {
        let known: Option<String> = self.db.read(|c| c.query_row("SELECT name FROM mask_bases WHERE kind = ? AND parent = ? AND ref = ? AND state = 'ready'", params![kind.as_str(), parent, r#ref], |r| r.get(0)).optional())?;
        Ok(known.is_some() && !self.old_mask_bases(kind, parent, fresh_since)?.iter().any(|(_, x)| x == r#ref))
    }

    /// Every data parent that has a masked base.
    pub fn mask_base_parents(&self) -> Result<Vec<(Kind, String)>> {
        let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT DISTINCT kind, parent FROM mask_bases", params![], |r| Ok((r.get(0)?, r.get(1)?))))?;
        Ok(rows.into_iter().filter_map(|(k, p)| Some((Kind::parse(&k).ok()?, p))).collect())
    }

    /// The masking rules' digests the projects keep for `kind:parent` now.
    fn projects_masking(&self, kind: Kind, parent: &str) -> Result<Vec<String>> {
        let key = format!("{}:{parent}", kind.as_str());
        let projects: Vec<String> = self.db.read(|c| c.query("SELECT DISTINCT project_id FROM previews", params![], |r| r.get(0)))?;
        let mut out = Vec::new();
        for p in projects {
            let s = match self.settings(&p) {
                // Nothing is branched for it meanwhile; its base is made again once it is.
                Err(Error::RulesUnread { .. }) => continue,
                read => read?,
            };
            // Bases are of full branches; one with no rules is masked by default all the same.
            if s.mode_of(kind, parent) == Some(crate::Mode::Branch) && s.masks(kind, parent, crate::Mode::Branch) {
                out.push(crate::engine::mask_base_digest(&p, &s.masking.get(&key).cloned().unwrap_or_default(), s.relations_of(&key)));
            }
        }
        Ok(out)
    }

    /// The masking rules a branch was last masked with (`crate::engine::mask_digest`).
    pub fn mask_digest(&self, id: &str, kind: Kind, parent: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .read(|c| c.query_row("SELECT mask_digest FROM resources WHERE preview_id = ? AND kind = ? AND parent = ?", [id, kind.as_str(), parent], |r| r.get(0)).optional())?
            .flatten())
    }

    /// A branch's schema lines as it was made, if kept ([`crate::schema::diff_since`]).
    pub fn base_schema(&self, id: &str, kind: Kind, parent: &str) -> Result<Option<Vec<String>>> {
        let json: Option<String> = self
            .db
            .read(|c| c.query_row("SELECT base_schema FROM resources WHERE preview_id = ? AND kind = ? AND parent = ?", [id, kind.as_str(), parent], |r| r.get(0)).optional())?
            .flatten();
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// Keep a branch's schema lines as it was made, or none (a new branch whose read failed: its
    /// changes are then compared with the parent alone, never with an older branch's lines).
    pub fn set_base_schema(&self, id: &str, kind: Kind, parent: &str, lines: Option<&[String]>) -> Result<()> {
        let json = lines.map(|l| serde_json::to_string(l).unwrap_or_default());
        self.db.write(|c| {
            c.execute("UPDATE resources SET base_schema = ? WHERE preview_id = ? AND kind = ? AND parent = ?", params![json, id, kind.as_str(), parent])?;
            Ok::<_, Error>(())
        })
    }

    pub fn set_mask_digest(&self, id: &str, kind: Kind, parent: &str, digest: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE resources SET mask_digest = ? WHERE preview_id = ? AND kind = ? AND parent = ?", [digest, id, kind.as_str(), parent])?;
            Ok::<_, Error>(())
        })
    }

    /// The page the change is about (`None`: its first page), and the word its description's
    /// `Preview:` line held when it was last heeded.
    pub fn page(&self, id: &str) -> Result<(Option<String>, Option<String>)> {
        Ok(self.db.read(|c| c.query_row("SELECT page, page_said FROM previews WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional())?.unwrap_or_default())
    }

    /// Set the page the change is about (a checked one: `page::check`; `None` its first page).
    pub fn set_page(&self, id: &str, page: Option<&str>) -> Result<()> {
        let n = self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE previews SET page = ? WHERE id = ?", params![page, id])?))?;
        if n == 0 {
            return Err(Error::NotFound(format!("no preview {id}")));
        }
        Ok(())
    }

    /// The description's line was heeded as it reads now (`said`: its word, `None` without one).
    pub fn set_page_said(&self, id: &str, said: Option<&str>) -> Result<()> {
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE previews SET page_said = ? WHERE id = ?", params![said, id])?))?;
        Ok(())
    }

    /// Until when the preview is kept past its TTL (`None`: its rules decide).
    pub fn kept_until(&self, id: &str) -> Result<Option<i64>> {
        Ok(self.db.read(|c| c.query_row("SELECT kept_until FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    /// The preview's own variables (`PUT …/env`), over the project's `env`.
    pub fn vars(&self, id: &str) -> Result<std::collections::BTreeMap<String, String>> {
        let raw: Option<String> = self.db.read(|c| c.query_row("SELECT vars FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten();
        self.open_vars(id, raw)
    }

    /// A preview's own variables as kept: sealed (`v1:…`, bound to its id) or, from before a key
    /// or without one, plain JSON. Sealed without this node having the key is an error, never an
    /// empty map: its services would start without them.
    fn open_vars(&self, id: &str, raw: Option<String>) -> Result<std::collections::BTreeMap<String, String>> {
        let Some(raw) = raw else { return Ok(Default::default()) };
        let json = if raw.starts_with("v1:") {
            let sealer = self.sealer.get().ok_or_else(|| Error::Internal(format!("{id}'s variables are sealed with ROLL_SECRET_KEY, which this node doesn't have")))?;
            sealer.open(&vars_aad(id), &raw).ok_or_else(|| Error::Internal(format!("{id}'s variables don't open with this ROLL_SECRET_KEY")))?
        } else {
            raw
        };
        Ok(serde_json::from_str(&json).unwrap_or_default())
    }

    /// Change the preview's own variables in one write (`f` may run again; it only edits the map).
    pub fn update_vars(&self, id: &str, f: impl Fn(&mut std::collections::BTreeMap<String, String>) -> Result<()>) -> Result<std::collections::BTreeMap<String, String>> {
        self.db.write(|c| {
            let raw: Option<Option<String>> = c.query_row("SELECT vars FROM previews WHERE id = ?", [id], |r| r.get(0)).optional()?;
            let Some(raw) = raw else { return Err(Error::NotFound(format!("no preview {id}"))) };
            let mut vars = self.open_vars(id, raw)?;
            f(&mut vars)?;
            // Sealed (the plain JSON of an older write goes at this one); with no key, refused:
            // never written in the clear.
            let raw = match (vars.is_empty(), self.sealer.get()) {
                (true, _) => None,
                (false, Some(s)) => Some(s.seal(&vars_aad(id), &serde_json::to_string(&vars).unwrap_or_default())),
                (false, None) => return Err(Error::BadRequest("a preview's own variables are kept sealed with ROLL_SECRET_KEY, which this node doesn't have: set it, or name the value in roll secrets".into())),
            };
            c.execute("UPDATE previews SET vars = ? WHERE id = ?", params![raw, id])?;
            Ok(vars)
        })
    }

    /// When the preview goes unless it's used or kept, once that's close ([`crate::engine`]'s
    /// warning; `None`: not close).
    pub fn goes_at(&self, id: &str) -> Result<Option<i64>> {
        Ok(self.db.read(|c| c.query_row("SELECT goes_at FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    /// The name of the project that reports this preview's change (or pull request) when it's
    /// another project's (roll previews' `refresh_voice`); `None`: this one reports it.
    pub fn reported_by(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT reported_by FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    /// Sets [`Store::reported_by`]: whether it changed (written only then).
    pub fn set_reported_by(&self, id: &str, by: Option<&str>) -> Result<bool> {
        if self.reported_by(id)?.as_deref() == by {
            return Ok(false);
        }
        Ok(self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE previews SET reported_by = ? WHERE id = ? AND reported_by IS DISTINCT FROM ?", params![by, id, by])?))? > 0)
    }

    /// The active previews of `repo`'s `branch` in every project (a Git URL service's branch has
    /// one in each project whose canvas holds the service).
    pub fn branch_rows(&self, repo: &str, branch: Option<&str>) -> Result<Vec<Row>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM previews WHERE repo = ? AND branch IS NOT DISTINCT FROM ? AND desired = 'active' ORDER BY id"), params![repo, branch], row))?)
    }

    pub fn set_goes_at(&self, id: &str, at: Option<i64>) -> Result<()> {
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE previews SET goes_at = ? WHERE id = ?", params![at, id])?))?;
        Ok(())
    }

    pub fn set_kept_until(&self, id: &str, until: Option<i64>) -> Result<()> {
        let n = self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE previews SET kept_until = ? WHERE id = ?", params![until, id])?))?;
        if n == 0 {
            return Err(Error::NotFound(format!("no preview {id}")));
        }
        Ok(())
    }

    /// Whether the preview's branches were told it's idle (and nothing used it since).
    pub fn idled(&self, id: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT idled FROM previews WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional())?.unwrap_or(0) != 0)
    }

    pub fn set_idled(&self, id: &str, idled: bool) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE previews SET idled = ? WHERE id = ?", params![idled as i64, id])?;
            Ok::<_, Error>(())
        })
    }

    /// Whether the preview's data is fresh (branched or reset) and its seed hasn't run on it.
    pub fn seed_needed(&self, id: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT seed_needed FROM previews WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional())?.unwrap_or(0) != 0)
    }

    /// Whether the seed has yet to run. Fresh data (a new branch, a reset) needs the seed, and
    /// the release and the schema's read again.
    pub fn set_seed_needed(&self, id: &str, needed: bool) -> Result<()> {
        self.db.write(|c| {
            match needed {
                true => c.execute("UPDATE previews SET seed_needed = 1, released = NULL, schema_head = NULL WHERE id = ?", [id])?,
                false => c.execute("UPDATE previews SET seed_needed = 0 WHERE id = ?", [id])?,
            };
            Ok::<_, Error>(())
        })
    }

    /// The head the project's `release` last ran at (on this data).
    pub fn released(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT released FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    /// The release ran at `head` in `ms`; the run before's time is kept to compare.
    pub fn set_released(&self, id: &str, head: &str, ms: i64) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE previews SET released = ?, prev_release_ms = release_ms, release_ms = ? WHERE id = ?", params![head, ms, id])?;
            Ok::<_, Error>(())
        })
    }

    /// The last head a converge ran (its gate passed: trusted, or approved), where the project's
    /// `teardown` runs; `None` once it has, or when nothing of the preview ever ran.
    pub fn ran_head(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT ran_head FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    pub fn set_ran_head(&self, id: &str, head: Option<&str>) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE previews SET ran_head = ? WHERE id = ?", params![head, id])?;
            Ok::<_, Error>(())
        })
    }

    /// What the preview's `teardown` said when it failed, kept until the change is told it went.
    pub fn teardown_error(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT teardown_error FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    pub fn set_teardown_error(&self, id: &str, error: &str) -> Result<()> {
        let error: String = error.chars().take(4000).collect();
        self.db.write(|c| {
            c.execute("UPDATE previews SET teardown_error = ? WHERE id = ?", params![error, id])?;
            Ok::<_, Error>(())
        })
    }

    /// The head the schema's changes were read at.
    pub fn schema_head(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT schema_head FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    /// The schema's changes read at [`Store::schema_head`] (`None`: none read).
    pub fn schema_changes(&self, id: &str) -> Result<Option<Vec<String>>> {
        let json: Option<String> = self.db.read(|c| c.query_row("SELECT schema_changes FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.flatten();
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// `risks`: [`crate::schema::risks`] of every line, the ones past `changes`' cap too.
    pub fn set_schema_changes(&self, id: &str, head: &str, changes: Option<&[String]>, risks: &[String]) -> Result<()> {
        let json = changes.map(|c| serde_json::to_string(c).expect("strings serialize"));
        let risks = serde_json::to_string(risks).expect("strings serialize");
        self.db.write(|c| {
            c.execute("UPDATE previews SET schema_head = ?, schema_changes = ?, schema_risks = ? WHERE id = ?", params![head, json, risks, id])?;
            Ok::<_, Error>(())
        })
    }

    /// The head a screenshot was last tried at (taken or not).
    pub fn screenshot_head(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT tried FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional())?.flatten())
    }

    pub fn set_screenshot(&self, id: &str, head: &str, png: &[u8], speed: Option<&crate::PageSpeed>, phone: Option<&[u8]>) -> Result<()> {
        let row = self.prepare_screenshot(id, head, png, speed, phone)?;
        self.db.write(|c| write_screenshot(c, id, head, &row))
    }

    /// What [`Store::set_screenshot`] writes, read and compared first (outside the write).
    fn prepare_screenshot(&self, id: &str, head: &str, png: &[u8], speed: Option<&crate::PageSpeed>, phone: Option<&[u8]>) -> Result<ScreenshotRow> {
        use base64::Engine as _;
        let b64e = base64::engine::general_purpose::STANDARD;
        let (b64, now) = (b64e.encode(png), self.now_ms()?);
        let phone_b64 = phone.map(|p| b64e.encode(p));
        let speed = speed.and_then(|s| serde_json::to_string(s).ok());
        // The one it replaces, at another head, is kept as "before", with how much changed (at
        // both widths).
        type Before = (String, String, Option<String>, Option<String>);
        let before: Option<Before> = self
            .db
            .read(|c| c.query_row("SELECT head, png, speed, phone_png FROM screenshots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?;
        let before = before.filter(|(h, p, _, _)| h != head && !p.is_empty());
        let changed = |old: Option<&String>, new: Option<&[u8]>| -> Option<i64> {
            let old = b64e.decode(old?).ok()?;
            crate::visual::changed(&old, new?).map(|f| (f * 10_000.0).round() as i64)
        };
        let change_bp = before.as_ref().and_then(|(_, p, _, _)| changed(Some(p), Some(png)));
        let phone_change_bp = before.as_ref().and_then(|(_, _, _, pp)| changed(pp.as_ref(), phone));
        Ok(ScreenshotRow { b64, now, phone_b64, speed, before, change_bp, phone_change_bp })
    }

    /// What went wrong while the latest screenshot's page loaded (after `set_screenshot`).
    pub fn set_page_report(&self, id: &str, health: Option<&crate::PageHealth>, a11y: Option<&crate::PageA11y>, text: Option<&str>, links: Option<&crate::PageLinks>, api: Option<&[String]>) -> Result<()> {
        let health = health.and_then(|h| serde_json::to_string(h).ok());
        let a11y = a11y.and_then(|a| serde_json::to_string(a).ok());
        let links = links.and_then(|l| serde_json::to_string(l).ok());
        let api = api.map(|ops| ops.join("\n"));
        self.db.write(|c| write_page_report(c, id, (&health, &a11y, text, &links, &api)))
    }

    pub fn page_a11y(&self, id: &str) -> Result<Option<crate::PageA11y>> {
        let row: Option<Option<String>> = self.db.read(|c| c.query_row("SELECT a11y FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional())?;
        Ok(row.flatten().and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn page_health(&self, id: &str) -> Result<Option<crate::PageHealth>> {
        let row: Option<Option<String>> = self.db.read(|c| c.query_row("SELECT health FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional())?;
        Ok(row.flatten().and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// How fast the page loaded at the latest screenshot, and at the one before.
    pub fn page_speed(&self, id: &str) -> Result<Option<crate::PageSpeedView>> {
        let row: Option<(Option<String>, Option<String>)> = self.db.read(|c| c.query_row("SELECT speed, prev_speed FROM screenshots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let Some((now, before)) = row else { return Ok(None) };
        let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<crate::PageSpeed>(&s).ok());
        Ok(parse(now).map(|now| crate::PageSpeedView { now: now.without_shapes(), before: parse(before).map(crate::PageSpeed::without_shapes) }))
    }

    /// How much the page changed since the screenshot before (its head, in basis points).
    pub fn visual_change(&self, id: &str) -> Result<Option<(String, i64)>> {
        let row: Option<(Option<String>, Option<i64>)> = self.db.read(|c| c.query_row("SELECT prev_head, change_bp FROM screenshots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        Ok(row.and_then(|(h, bp)| Some((h?, bp?))))
    }

    /// Keep baseline `id`'s latest screenshots (desktop, phone, other pages) as its history at
    /// `head`, so changes that left the default branch there are compared with them; the last
    /// [`BASE_HISTORY`] heads stay.
    pub fn keep_base_history(&self, id: &str, head: &str) -> Result<()> {
        let Some(shots) = self.latest_shots(id)? else { return Ok(()) };
        let pages = serde_json::to_string(&shots.pages).map_err(|e| Error::Internal(e.to_string()))?;
        let page_reports = serde_json::to_string(&shots.page_reports).map_err(|e| Error::Internal(e.to_string()))?;
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO base_history (preview_id, head, png, phone_png, pages, at, speed, a11y, health, text, links, page_reports, api) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, head) DO UPDATE SET png = excluded.png, phone_png = excluded.phone_png, pages = excluded.pages, at = excluded.at, speed = excluded.speed, \
                 a11y = excluded.a11y, health = excluded.health, text = excluded.text, links = excluded.links, page_reports = excluded.page_reports, api = excluded.api",
                params![id, head, shots.png, shots.phone, pages, now, shots.speed, shots.a11y, shots.health, shots.text, shots.links, page_reports, shots.api],
            )?;
            c.execute(&format!("DELETE FROM base_history WHERE preview_id = ? AND head NOT IN (SELECT head FROM base_history WHERE preview_id = ? ORDER BY at DESC LIMIT {BASE_HISTORY})"), [id, id])?;
            Ok::<_, Error>(())
        })
    }

    /// A preview's latest screenshots, base64: desktop, phone, and its other pages by path.
    fn latest_shots(&self, id: &str) -> Result<Option<Shots>> {
        type Raw = (String, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
        let row: Option<Raw> = self.db.read(|c| {
            c.query_row("SELECT head, png, phone_png, speed, a11y, health, text, links, api FROM screenshots WHERE preview_id = ?", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
            })
            .optional()
        })?;
        let Some((head, png, phone, speed, a11y, health, text, links, api)) = row else { return Ok(None) };
        let pages: Vec<(String, String, Option<String>)> = self.db.read(|c| c.query("SELECT path, png, report FROM page_shots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let page_reports = pages.iter().filter_map(|(p, _, r)| Some((p.clone(), r.clone()?))).collect();
        Ok(Some(Shots { head, png, phone, pages: pages.into_iter().map(|(p, png, _)| (p, png)).collect(), speed, a11y, health, text, links, api, page_reports }))
    }

    /// Baseline `id`'s screenshots at `head`, from its history.
    fn shots_at(&self, id: &str, head: &str) -> Result<Option<Shots>> {
        type Raw = (String, Option<String>, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
        let row: Option<Raw> = self.db.read(|c| {
            c.query_row("SELECT png, phone_png, pages, speed, a11y, health, text, links, page_reports, api FROM base_history WHERE preview_id = ? AND head = ?", [id, head], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
            })
            .optional()
        })?;
        Ok(row.map(|(png, phone, pages, speed, a11y, health, text, links, page_reports, api)| Shots {
            head: head.to_string(),
            png,
            phone,
            pages: serde_json::from_str(&pages).unwrap_or_default(),
            speed,
            a11y,
            health,
            text,
            links,
            api,
            page_reports: page_reports.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default(),
        }))
    }

    /// Compare preview `id`'s latest screenshots (desktop, phone, other pages) with preview
    /// `base`'s, the project's preview of `branch` (the default branch: Chromatic's baseline), and
    /// keep how much differs. With `at` (where the change left the branch) and the baseline's
    /// screenshots there still kept, with those (Chromatic's ancestor build): main's own changes
    /// since aren't the change's. Nothing kept when either has none.
    pub fn compare_with_base(&self, id: &str, base: &str, branch: &str, at: Option<&str>) -> Result<()> {
        use base64::Engine as _;
        let b64e = base64::engine::general_purpose::STANDARD;
        let theirs = match at {
            Some(h) => match self.shots_at(base, h)? {
                Some(s) => Some(s),
                None => self.latest_shots(base)?,
            },
            None => self.latest_shots(base)?,
        };
        let (Some(ours), Some(theirs)) = (self.latest_shots(id)?, theirs) else { return Ok(()) };
        let bp = |a: Option<&String>, b: Option<&String>| -> Option<i64> {
            let (a, b) = (b64e.decode(a?).ok()?, b64e.decode(b?).ok()?);
            crate::visual::changed(&b, &a).map(|f| (f * 10_000.0).round() as i64)
        };
        // Each page against the baseline's at the same path, with what the change is (pages
        // changed the same way are grouped for review); the first page too, at desktop width.
        let compared = |a: &String, b: Option<&String>| -> Option<(i64, Option<String>)> {
            let (a, b) = (b64e.decode(a).ok()?, b64e.decode(b?).ok()?);
            crate::visual::compare(&b, &a).map(|(f, sig)| ((f * 10_000.0).round() as i64, sig))
        };
        let (change, first_sig) = match compared(&ours.png, Some(&theirs.png)) {
            Some((bp, sig)) => (Some(bp), sig),
            None => (None, None),
        };
        let phone = bp(ours.phone.as_ref(), theirs.phone.as_ref());
        let report = |m: &std::collections::BTreeMap<String, String>, p: &str| m.get(p).and_then(|r| serde_json::from_str::<crate::PageReport>(r).ok());
        // A flow's checkpoint has a baseline only in main's of the same steps (a flow edited
        // since the change branched, or made after its merge base, has none yet there): never
        // compared across them, so never under review for what the edit changed.
        let unlike = |path: &str| -> Option<&'static str> {
            crate::flows::flow_entry(path)?;
            let (now, then) = (report(&ours.page_reports, path).and_then(|r| r.flow), report(&theirs.page_reports, path).and_then(|r| r.flow));
            match (now, then) {
                (Some(a), Some(b)) if a == b && theirs.pages.contains_key(path) => None,
                (Some(_), Some(_)) => Some("no baseline yet: main replayed other steps of this flow at the change's merge base (the flow changed since)"),
                _ => Some("no baseline yet: main hasn't replayed this flow at the change's merge base"),
            }
        };
        let page_bps: Vec<PageAgainstBase> = ours
            .pages
            .iter()
            .map(|(path, png)| match unlike(path) {
                Some(why) => (path.clone(), None, None, Some(why)),
                None => match compared(png, theirs.pages.get(path)) {
                    Some((bp, sig)) => (path.clone(), Some(bp), sig, None),
                    None => (path.clone(), None, None, None),
                },
            })
            .collect();
        // A flow's checkpoint: how main's replay of the same steps went there, at the merge base,
        // else at main's latest run (a flow edited since the change branched is replayed by main
        // at once: whether it fails there too is what says a failure isn't the change's).
        let latest = if at.is_some() && ours.pages.keys().any(|p| crate::flows::flow_entry(p).is_some() && unlike(p).is_some()) { self.latest_shots(base)? } else { None };
        let flow_main = |path: &str| -> Option<Option<crate::flows::FlowFailure>> {
            let now = report(&ours.page_reports, path)?.flow?;
            [Some(&theirs), latest.as_ref()].into_iter().flatten().find_map(|main| {
                let r = report(&main.page_reports, path).filter(|r| r.flow.as_deref() == Some(now.as_str()) && main.pages.contains_key(path))?;
                Some(crate::flows::FlowFailure::of(&r))
            })
        };
        // Each other page's checks against main's page at the same path.
        let page_against: Vec<(String, Option<String>)> = ours
            .pages
            .keys()
            .map(|path| {
                let mut against = report(&ours.page_reports, path).zip(report(&theirs.page_reports, path)).filter(|_| unlike(path).is_none()).map(|(a, b)| a.against(&b));
                if let Some(main) = flow_main(path) {
                    against.get_or_insert_with(Default::default).flow_main = Some(main);
                }
                (path.clone(), against.and_then(|a| serde_json::to_string(&a).ok()))
            })
            .collect();
        // The first page's words against the baseline's (Chromatic's DOM snapshots), when both were read.
        let text = ours.text.as_deref().zip(theirs.text.as_deref()).and_then(|(now, then)| serde_json::to_string(&crate::visual::text_diff(then, now)).ok());
        // Its API against the baseline's (`checks.openapi`), when both were read: the operations
        // added and removed, and what breaks inside the ones both keep.
        let both = ours.api.as_deref().zip(theirs.api.as_deref());
        let api = both.and_then(|(now, then)| serde_json::to_string(&crate::visual::text_diff(&crate::openapi::operations(then), &crate::openapi::operations(now))).ok());
        let api_breaking = both.and_then(|(now, then)| serde_json::to_string(&crate::openapi::breaking(then, now)).ok());
        // Main's document was read and the change's wasn't (gone, broken, too big, too slow).
        let api_unread = ours.api.is_none() && theirs.api.is_some();
        self.db.write(|c| {
            c.execute(
                "UPDATE screenshots SET base_preview = ?, base_branch = ?, base_change_bp = ?, base_phone_bp = ?, base_head = ?, base_speed = ?, base_a11y = ?, base_health = ?, base_text = ?, \
                 base_links = ?, base_api = ?, base_api_breaking = ?, base_api_unread = ?, base_sig = ? WHERE preview_id = ?",
                params![base, branch, change, phone, theirs.head, theirs.speed, theirs.a11y, theirs.health, text, theirs.links, api, api_breaking, api_unread, first_sig, id],
            )?;
            for (path, bp, sig, none) in &page_bps {
                c.execute("UPDATE page_shots SET base_bp = ?, base_sig = ?, base_none = ? WHERE preview_id = ? AND path = ?", params![bp, sig, none, id, path])?;
            }
            for (path, against) in &page_against {
                c.execute("UPDATE page_shots SET against = ? WHERE preview_id = ? AND path = ?", params![against, id, path])?;
            }
            Ok::<_, Error>(())
        })
    }

    /// The baseline's screenshot a change was compared with (`page`: another page; `phone`: at a
    /// phone's width): from its history when it was compared at an older head.
    pub fn base_screenshot(&self, id: &str, phone: bool, page: Option<&str>) -> Result<Option<Vec<u8>>> {
        use base64::Engine as _;
        let Some(b) = self.base_change(id)? else { return Ok(None) };
        let shots = match &b.head {
            Some(h) => match self.shots_at(&b.preview, h)? {
                Some(s) => Some(s),
                None => self.latest_shots(&b.preview)?,
            },
            None => self.latest_shots(&b.preview)?,
        };
        let Some(s) = shots else { return Ok(None) };
        let b64 = match (page, phone) {
            (Some(p), _) => s.pages.get(p).cloned(),
            (None, true) => s.phone,
            (None, false) => Some(s.png),
        };
        Ok(b64.and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok()))
    }

    /// How much the page differs from the default branch's preview (its branch, basis points
    /// at both widths), that preview, and the head of it compared with.
    pub fn base_change(&self, id: &str) -> Result<Option<BaseRow>> {
        Ok(self.shot_facts(id)?.base)
    }

    /// What a preview's screenshot row says, without its PNGs: one read for the view (a list of
    /// previews is one of these each, not twenty, and never the images).
    fn shot_facts(&self, id: &str) -> Result<ShotFacts> {
        fn json<T: serde::de::DeserializeOwned>(s: Option<String>) -> Option<T> {
            s.and_then(|s| serde_json::from_str(&s).ok())
        }
        let row = self.db.read(|c| {
            c.query_row(
                "SELECT CASE WHEN png <> '' THEN at END, head, prev_head, change_bp, phone_change_bp, phone_png IS NOT NULL, speed, prev_speed, health, a11y, \
                 base_preview, base_branch, base_change_bp, base_phone_bp, base_head, base_speed, base_a11y, base_health, base_text, links, base_links, base_api, base_api_breaking, base_api_unread FROM screenshots WHERE preview_id = ?",
                [id],
                |r| {
                    let base = match (r.get::<_, Option<String>>(10)?, r.get::<_, Option<String>>(11)?, r.get::<_, Option<i64>>(12)?) {
                        (Some(preview), Some(branch), Some(change_bp)) => Some(BaseRow {
                            preview,
                            branch,
                            change_bp,
                            phone_bp: r.get(13)?,
                            head: r.get(14)?,
                            speed: json(r.get(15)?),
                            a11y: json(r.get(16)?),
                            health: json(r.get(17)?),
                            text: json(r.get(18)?),
                            links: json(r.get(20)?),
                            api: json(r.get(21)?),
                            api_breaking: json(r.get(22)?).unwrap_or_default(),
                            api_unread: r.get::<_, Option<bool>>(23)?.unwrap_or(false),
                        }),
                        _ => None,
                    };
                    Ok(ShotFacts {
                        at: r.get(0)?,
                        head: r.get(1)?,
                        prev_head: r.get(2)?,
                        change_bp: r.get(3)?,
                        phone_change_bp: r.get(4)?,
                        has_phone: r.get(5)?,
                        speed: json(r.get(6)?),
                        prev_speed: json(r.get(7)?),
                        health: json(r.get(8)?),
                        a11y: json(r.get(9)?),
                        links: json(r.get(19)?),
                        base,
                    })
                },
            )
            .optional()
        })?;
        Ok(row.unwrap_or_default())
    }

    /// Keep the other pages a screenshot at `head` took (`checks.pages`), each with the one it
    /// replaces at another head and how much changed; pages no longer in `wanted` go.
    pub fn set_page_shots(&self, id: &str, head: &str, pages: &[crate::ports::PageShot], wanted: &[String]) -> Result<()> {
        let rows = self.prepare_page_shots(id, head, pages)?;
        self.db.write(|c| write_page_shots(c, id, head, &rows, wanted))
    }

    /// A picture the team's own tests sent (`snap:<name>`, Argos's and Percy's SDKs) at `head`:
    /// a page of the visual review like any other, compared with the one it replaces at an
    /// earlier head. At most [`SNAPSHOTS_MAX`] a preview.
    pub fn put_snapshot(&self, id: &str, head: &str, name: &str, png: &[u8]) -> Result<()> {
        let path = format!("snap:{name}");
        let rows = self.prepare_page_shots(id, head, &[crate::ports::PageShot { path: path.clone(), png: png.to_vec(), errors: 0, report: Default::default() }])?;
        use base64::Engine as _;
        let new = base64::engine::general_purpose::STANDARD.encode(png);
        self.db.write(|c| {
            let others: i64 = c.query_row("SELECT COUNT(*) FROM page_shots WHERE preview_id = ? AND path LIKE 'snap:%' AND path <> ?", params![id, path], |r| r.get(0))?;
            if others as usize >= SNAPSHOTS_MAX {
                return Err(Error::Conflict(format!("the preview has {SNAPSHOTS_MAX} snapshots")));
            }
            // Another picture by the same name: what was accepted or refused isn't this one.
            let was: Option<String> = c.query_row("SELECT png FROM page_shots WHERE preview_id = ? AND path = ?", params![id, path], |r| r.get(0)).optional()?;
            if was.is_some_and(|w| w != new) {
                c.execute("DELETE FROM visual_page_accepts WHERE preview_id = ? AND path = ?", params![id, path])?;
                c.execute("DELETE FROM visual_page_refusals WHERE preview_id = ? AND path = ?", params![id, path])?;
            }
            upsert_page_shots(c, id, head, &rows)
        })
    }

    /// What [`Store::set_page_shots`] writes, read and compared first (outside the write).
    fn prepare_page_shots(&self, id: &str, head: &str, pages: &[crate::ports::PageShot]) -> Result<Vec<PageShotRow>> {
        use base64::Engine as _;
        let b64e = base64::engine::general_purpose::STANDARD;
        let mut rows = Vec::new();
        for p in pages {
            let before: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT head, png FROM page_shots WHERE preview_id = ? AND path = ?", [id, &p.path], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
            let before = before.filter(|(h, _)| h != head);
            let change_bp = before.as_ref().and_then(|(_, old)| crate::visual::changed(&b64e.decode(old).ok()?, &p.png)).map(|f| (f * 10_000.0).round() as i64);
            let report = serde_json::to_string(&p.report).ok();
            rows.push((p.path.clone(), b64e.encode(&p.png), p.errors as i64, before, change_bp, report));
        }
        Ok(rows)
    }

    /// A screenshot run kept whole, in one transaction: the first page's picture, its checks and
    /// the other pages. Anything comparing against it (a change against main's baseline, main's
    /// baseline against waiting changes) sees all of it or none: kept in three writes, a
    /// comparison could see the picture before its checks and pages (screenshots run side by
    /// side) and keep that half for good.
    pub fn keep_shot(&self, id: &str, head: &str, shot: &crate::ports::Shot, pages: &[crate::ports::PageShot], wanted: &[String]) -> Result<()> {
        let row = self.prepare_screenshot(id, head, &shot.png, shot.speed.as_ref(), shot.phone.as_deref())?;
        let page_rows = self.prepare_page_shots(id, head, pages)?;
        let health = shot.health.as_ref().and_then(|h| serde_json::to_string(h).ok());
        let a11y = shot.a11y.as_ref().and_then(|a| serde_json::to_string(a).ok());
        let links = shot.links.as_ref().and_then(|l| serde_json::to_string(l).ok());
        let api = shot.api.as_ref().map(|ops| ops.join("\n"));
        self.db.write(|c| {
            write_screenshot(c, id, head, &row)?;
            write_page_report(c, id, (&health, &a11y, shot.text.as_deref(), &links, &api))?;
            write_page_shots(c, id, head, &page_rows, wanted)
        })
    }

    /// The other pages' screenshots, by path: how each changed and compares with the baseline's.
    pub fn page_checks(&self, id: &str) -> Result<Vec<crate::PageCheck>> {
        type Raw = (String, i64, Option<String>, Option<i64>, Option<i64>, Option<String>, Option<String>, Option<String>, Option<String>, String);
        let (rows, shot): (Vec<Raw>, Option<String>) = self.db.read(|c| {
            let rows = c.query("SELECT path, errors, prev_head, change_bp, base_bp, report, against, base_sig, base_none, head FROM page_shots WHERE preview_id = ? ORDER BY path", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
            })?;
            Ok::<_, Error>((rows, c.query_row("SELECT head FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional()?))
        })?;
        Ok(rows
            .into_iter()
            .map(|(path, errors, since, change, base, report, against, sig, base_none, head)| {
                let report: crate::PageReport = report.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default();
                // A flow's checkpoint an earlier head's run took, kept at this one (not replayed).
                let kept_from = (crate::flows::flow_key(&path).is_some() && shot.as_deref().is_some_and(|s| s != head)).then_some(head);
                (path, errors, since, change, base, report, against.and_then(|a| serde_json::from_str(&a).ok()), sig, base_none, kept_from)
            })
            .map(|(path, errors, since, change, base, report, against, sig, base_none, kept_from)| crate::PageCheck {
                kept_from,
                path,
                errors: errors as u32,
                since: since.filter(|_| change.is_some()),
                percent: change.map(|bp| bp as f64 / 100.0),
                base_percent: base.map(|bp| bp as f64 / 100.0),
                a11y: report.a11y,
                links: report.links,
                against,
                unstable: report.unstable,
                step: report.step,
                step_at: report.step_at,
                retried: report.retried,
                signin: report.signin,
                step_ms: report.step_ms,
                play: report.play,
                play_error: report.play_error,
                play_step: report.play_step,
                base_group: sig.filter(|_| base.is_some()),
                base_none,
            })
            .collect())
    }

    /// `by` accepted how the preview's pages look at the latest screenshot's head (`None`: no
    /// screenshot to accept): `page` only (`""` the first page, else another page's path), or
    /// every page taken there.
    /// `seen`: the head whose screenshots were looked at; refused (`Conflict`) when a newer one
    /// came in meanwhile, so nobody accepts pages they didn't see.
    pub fn accept_visual(&self, id: &str, by: &str, seen: Option<&str>, page: Option<&str>) -> Result<Option<String>> {
        self.judge_visual(id, by, seen, page, None)
    }

    /// `by` refused how the preview's pages look at the latest screenshot's head (Chromatic's
    /// Deny), as [`Store::accept_visual`] accepts them, with why (one line): the review fails
    /// until a new head, or until someone accepts those pages.
    pub fn refuse_visual(&self, id: &str, by: &str, seen: Option<&str>, page: Option<&str>, reason: &str) -> Result<Option<String>> {
        self.judge_visual(id, by, seen, page, Some(reason))
    }

    /// An accept (`refused: None`) or a refusal of the pages `page` names, at the latest head.
    fn judge_visual(&self, id: &str, by: &str, seen: Option<&str>, page: Option<&str>, refused: Option<&str>) -> Result<Option<String>> {
        let now = self.now_ms()?;
        // Read and written in one transaction: a screenshot landing in between can't be accepted.
        self.db.write(|c| {
            let head: Option<String> = c.query_row("SELECT head FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional()?;
            let Some(head) = head.filter(|h| !h.is_empty()) else { return Ok(None) };
            if seen.is_some_and(|s| s != head) {
                return Err(Error::Conflict(format!("a newer screenshot came in (at {}): look at it first", head.chars().take(12).collect::<String>())));
            }
            let others: Vec<String> = c.query("SELECT path FROM page_shots WHERE preview_id = ?", [id], |r| r.get(0))?;
            let pages: Vec<String> = match page {
                // Every page, and the stories it didn't take (whether or not it left any).
                None => std::iter::once(String::new()).chain(others).chain(std::iter::once(crate::UNTAKEN_STORIES.to_string())).collect(),
                Some(p) if p == crate::UNTAKEN_STORIES => vec![p.to_string()],
                // Every page changed the same way (its group: a signature's first 12 characters).
                Some(p) if p.starts_with("group:") => {
                    let g = &p["group:".len()..];
                    if g.len() != 12 || !g.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(Error::BadRequest("a group is 12 hex characters (visual_review.pages[].group)".into()));
                    }
                    let mut these: Vec<String> = c.query("SELECT path FROM page_shots WHERE preview_id = ? AND base_sig = ?", params![id, g], |r| r.get(0))?;
                    let first: Option<String> = c.query_row("SELECT base_sig FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional()?.flatten();
                    if first.as_deref() == Some(g) {
                        these.insert(0, String::new());
                    }
                    if these.is_empty() {
                        return Err(Error::NotFound(format!("no pages changed as group {g}")));
                    }
                    these
                }
                Some(p) if p.is_empty() || others.iter().any(|o| o == p) => vec![p.to_string()],
                Some(p) => return Err(Error::NotFound(format!("the preview has no screenshot of {p:?}"))),
            };
            for path in pages {
                // One verdict per page: an accept clears its refusal, a refusal its accept.
                match refused {
                    None => {
                        c.execute(
                            "INSERT INTO visual_page_accepts (preview_id, path, head, by, at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (preview_id, path) DO UPDATE SET head = excluded.head, by = excluded.by, at = excluded.at",
                            params![id, path, head, by, now],
                        )?;
                        c.execute("DELETE FROM visual_page_refusals WHERE preview_id = ? AND path = ?", params![id, path])?;
                    }
                    Some(reason) => {
                        c.execute(
                            "INSERT INTO visual_page_refusals (preview_id, path, head, by, at, reason) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (preview_id, path) DO UPDATE SET head = excluded.head, by = excluded.by, at = excluded.at, reason = excluded.reason",
                            params![id, path, head, by, now, reason],
                        )?;
                        c.execute("DELETE FROM visual_page_accepts WHERE preview_id = ? AND path = ?", params![id, path])?;
                    }
                }
            }
            Ok::<_, Error>(Some(head))
        })
    }

    /// After a screenshot: each page accepted at the head just before is accepted at this one when
    /// it looks exactly as it did there (Chromatic carries accepted baselines forward), so a push
    /// that changes nothing visible isn't reviewed again, and one that changes a page asks only
    /// about that page. A flow's checkpoint whose replay failed at this head is never carried: its
    /// failure needs someone at this head. `true` when an acceptance moved.
    /// `threshold`: the project's `checks.visual_threshold`; a page that changed less is as it was.
    pub fn carry_acceptance(&self, id: &str, threshold: f64) -> Result<bool> {
        let as_was = move |bp: Option<i64>| bp.is_some_and(|bp| bp as f64 / 100.0 <= threshold);
        self.db.write(|c| {
            // (head, the head before, desktop change, phone change)
            type Shot = (String, Option<String>, Option<i64>, Option<i64>);
            let shot: Option<Shot> =
                c.query_row("SELECT head, prev_head, change_bp, phone_change_bp FROM screenshots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
            let Some((head, Some(prev), desktop, phone)) = shot else { return Ok(false) };
            // Each page's (path, the head before, change): the first page's at both widths.
            let mut same: Vec<String> = Vec::new();
            if as_was(desktop) && (phone.is_none() || as_was(phone)) {
                same.push(String::new());
            }
            // (path, the head before, change, report)
            type Page = (String, Option<String>, Option<i64>, Option<String>);
            let pages: Vec<Page> =
                c.query("SELECT path, prev_head, change_bp, report FROM page_shots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            // Never onto a flow's checkpoint whose replay failed at this head: that failure is
            // under review whatever its picture, until someone accepts it here.
            let failed = |report: &Option<String>| report.as_deref().and_then(|r| serde_json::from_str::<crate::PageReport>(r).ok()).is_some_and(|r| crate::flows::FlowFailure::of(&r).is_some());
            same.extend(pages.into_iter().filter(|(path, h, bp, report)| h.as_deref() == Some(prev.as_str()) && as_was(*bp) && !(crate::flows::flow_entry(path).is_some() && failed(report))).map(|(p, ..)| p));
            let mut moved = false;
            for path in same {
                moved |= c.execute("UPDATE visual_page_accepts SET head = ? WHERE preview_id = ? AND path = ? AND head = ?", [head.as_str(), id, path.as_str(), prev.as_str()])? > 0;
            }
            Ok::<_, Error>(moved)
        })
    }

    /// The visual review of a change's preview (`github.visual_review`), once its pages were
    /// compared with the baseline's: each page that differs, who accepted it at this head, and
    /// the change accepted once every one of them is.
    /// `first_unstable`: the first page moves by itself (its review says so).
    #[allow(clippy::too_many_arguments)]
    fn visual_review(&self, r: &Row, rule: crate::settings::VisualReviewRule, threshold: f64, base: Option<&crate::BaseChange>, pages: &[crate::PageCheck], first_unstable: bool, shot: Option<String>, untaken: u32) -> Result<Option<crate::VisualReview>> {
        if r.change_id.is_none() || rule == crate::settings::VisualReviewRule::Off {
            return Ok(None);
        }
        let Some(base) = base else { return Ok(None) };
        let accepts: Vec<(String, String, String, i64)> = self.db.read(|c| c.query("SELECT path, head, by, at FROM visual_page_accepts WHERE preview_id = ?", [&r.id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?))))?;
        let accepted = |path: &str| accepts.iter().find(|(p, h, _, _)| p == path && shot.as_deref() == Some(h.as_str())).map(|(_, _, by, at)| (by.clone(), *at));
        // Refusals at this head (a new head asks again).
        let refusals: Vec<(String, String, String, i64, String)> =
            self.db.read(|c| c.query("SELECT path, head, by, at, reason FROM visual_page_refusals WHERE preview_id = ?", [&r.id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?))))?;
        let refusal = |path: &str| {
            refusals.iter().find(|(p, h, ..)| p == path && shot.as_deref() == Some(h.as_str())).map(|(_, _, by, at, reason)| crate::Refusal { by: by.clone(), at: *at, reason: reason.clone() })
        };
        let first = base.percent.max(base.phone_percent.unwrap_or(0.0));
        // What each changed page's change is: the first page's from its row, the others' checks.
        let first_sig: Option<String> = self.db.read(|c| c.query_row("SELECT base_sig FROM screenshots WHERE preview_id = ?", [&r.id], |x| x.get(0)).optional())?.flatten();
        let sig_of = |path: &str| if path.is_empty() { first_sig.clone() } else { pages.iter().find(|p| p.path == path).and_then(|p| p.base_group.clone()) };
        let changed: Vec<(String, f64)> =
            std::iter::once((String::new(), first)).chain(pages.iter().filter_map(|p| Some((p.path.clone(), p.base_percent?)))).filter(|(_, pct)| *pct > threshold).collect();
        let mut reviews: Vec<crate::PageReview> = changed
            .iter()
            .map(|(path, percent)| {
                let a = accepted(path);
                let unstable = if path.is_empty() { first_unstable } else { pages.iter().any(|p| p.path == *path && p.unstable) };
                // Its group, when another page under review shares it.
                let group = sig_of(path).filter(|g| changed.iter().filter(|(q, _)| sig_of(q).as_ref() == Some(g)).count() > 1);
                crate::PageReview { path: path.clone(), percent: *percent, by: a.as_ref().map(|(by, _)| by.clone()), at: a.map(|(_, at)| at), unstable, group, refused: refusal(path), failed: None }
            })
            .collect();
        // A flow that failed where main's same steps didn't: its checkpoint is under review for
        // that, whatever its picture (a failure on main too is main's, and holds nothing).
        let mut flows = crate::flows::results(pages);
        if !flows.is_empty() {
            use crate::flows::FlowState;
            let kept = self.flows(&r.project_id)?;
            let first = self.services(&r.id)?.into_iter().next().map(|s| s.name);
            // Kept because none of their code is in the push, or replayed because main's replay
            // kept no coverage of them (Chromium's): said so.
            let fact = self.runtime_fact::<crate::FlowsKept>(&r.id, crate::FLOWS_KEPT)?.filter(|k| shot.as_deref() == Some(k.head.as_str())).unwrap_or_default();
            for f in flows.iter_mut() {
                if f.kept_from.is_some() && f.engine.is_none() && fact.not_its_code.contains(&f.name) {
                    f.kept_why = Some(crate::flows::KeptWhy::NotItsCode);
                }
                if f.kept_from.is_none() && f.engine.is_none() {
                    f.replayed_why = fact.replayed.get(&f.name).copied();
                }
                let flow = kept.iter().find(|k| k.name == f.name);
                // Main's runs of its current steps in its engine, each engine's its own.
                let main = flow.and_then(|k| k.last_run.as_ref().filter(|l| l.version == 0 || l.version == k.version)).map(|l| l.main_recent(f.engine.as_deref())).unwrap_or_default();
                // A flake here where main's runs of the same steps never were: said (never held).
                if f.state == FlowState::Flaky && main.len() >= crate::flows::STEADY_RUNS && !main.contains(&FlowState::Flaky) {
                    f.steady_on_main = Some(main.len() as u32);
                }
                // Flaky on main often enough lately: it runs and reports, and holds nothing.
                f.quarantined = crate::flows::quarantine(main);
                if f.state == FlowState::NeedsSignIn {
                    f.sign_in = flow.and_then(|k| k.from.service.clone()).or_else(|| first.clone());
                }
            }
            // A flow in quarantine in an engine never holds the change there: none of its
            // checkpoints are under review, whatever their pictures.
            let quarantined: Vec<(&str, Option<&str>)> = flows.iter().filter(|f| f.quarantined.is_some()).map(|f| (f.name.as_str(), f.engine.as_deref())).collect();
            reviews.retain(|p| !crate::flows::flow_key(&p.path).is_some_and(|k| quarantined.contains(&(k.name, k.engine))));
        }
        for f in flows.iter().filter(|f| f.state == crate::flows::FlowState::Failed && f.quarantined.is_none()) {
            let Some(path) = &f.page else { continue };
            match reviews.iter_mut().find(|p| p.path == *path) {
                Some(p) => p.failed = f.failed.clone(),
                None => {
                    let a = accepted(path);
                    let percent = pages.iter().find(|p| p.path == *path).and_then(|p| p.base_percent).unwrap_or(0.0);
                    reviews.push(crate::PageReview { path: path.clone(), percent, by: a.as_ref().map(|(by, _)| by.clone()), at: a.map(|(_, at)| at), unstable: false, group: None, refused: refusal(path), failed: f.failed.clone() });
                }
            }
        }
        // The stories the change touched that this head's run didn't take: unseen, so under
        // review as one more entry (never carried to another head: each run leaves its own).
        if untaken > 0 {
            let a = accepted(crate::UNTAKEN_STORIES);
            reviews.push(crate::PageReview { path: crate::UNTAKEN_STORIES.into(), percent: 0.0, by: a.as_ref().map(|(by, _)| by.clone()), at: a.map(|(_, at)| at), unstable: false, group: None, refused: refusal(crate::UNTAKEN_STORIES), failed: None });
        }
        let percent = changed.iter().map(|(_, p)| *p).fold(0.0_f64, f64::max);
        // One page refused is the change's: it fails, whoever accepted the rest.
        let refused = reviews.iter().filter_map(|p| p.refused.clone()).max_by_key(|r| r.at);
        let state = if reviews.is_empty() {
            crate::VisualState::Unchanged
        } else if refused.is_some() {
            crate::VisualState::Refused
        } else if reviews.iter().all(|p| p.by.is_some()) {
            crate::VisualState::Accepted
        } else {
            crate::VisualState::Changed
        };
        // Who accepted it: whoever accepted its last page (refused: who last refused one).
        let last = reviews.iter().filter(|_| state == crate::VisualState::Accepted).max_by_key(|p| p.at);
        let (by, at) = match &refused {
            Some(r) => (Some(r.by.clone()), Some(r.at)),
            None => (last.and_then(|p| p.by.clone()), last.and_then(|p| p.at)),
        };
        let reason = refused.map(|r| r.reason);
        // The other engines that didn't replay the flows at this head, and why: said, never held.
        let engines_missed = match self.runtime_fact::<crate::FlowsMissed>(&r.id, crate::FLOWS_MISSED)? {
            Some(m) if shot.as_deref() == Some(m.head.as_str()) => m.missed,
            _ => Vec::new(),
        };
        Ok(Some(crate::VisualReview { state, branch: base.branch.clone(), percent, by, at, required: rule == crate::settings::VisualReviewRule::Required, head: shot.unwrap_or_default(), pages: reviews, untaken, reason, flows, engines_missed }))
    }

    /// Another page's screenshot (`previous`: the one before it).
    pub fn page_screenshot(&self, id: &str, path: &str, previous: bool) -> Result<Option<Vec<u8>>> {
        use base64::Engine as _;
        let col = if previous { "prev_png" } else { "png" };
        let row: Option<Option<String>> = self.db.read(|c| c.query_row(&format!("SELECT {col} FROM page_shots WHERE preview_id = ? AND path = ?"), [id, path], |r| r.get(0)).optional())?;
        Ok(row.flatten().and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok()))
    }

    /// The phone-width screenshot (`previous`: the one before it), if one was taken.
    pub fn phone_screenshot(&self, id: &str, previous: bool) -> Result<Option<Vec<u8>>> {
        use base64::Engine as _;
        let col = if previous { "prev_phone_png" } else { "phone_png" };
        let row: Option<Option<String>> = self.db.read(|c| c.query_row(&format!("SELECT {col} FROM screenshots WHERE preview_id = ?"), [id], |r| r.get(0)).optional())?;
        Ok(row.flatten().and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok()))
    }

    /// How much the phone-width page changed since the one before (basis points).
    pub fn phone_change(&self, id: &str) -> Result<Option<i64>> {
        let row: Option<Option<i64>> = self.db.read(|c| c.query_row("SELECT phone_change_bp FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional())?;
        Ok(row.flatten())
    }

    /// The screenshot before the latest (another head's), for comparing.
    pub fn previous_screenshot(&self, id: &str) -> Result<Option<Vec<u8>>> {
        use base64::Engine as _;
        let row: Option<Option<String>> = self.db.read(|c| c.query_row("SELECT prev_png FROM screenshots WHERE preview_id = ?", [id], |r| r.get(0)).optional())?;
        Ok(row.flatten().and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok()))
    }

    /// A screenshot was tried at `head` and not taken: not tried again there, and the last one
    /// taken (another head's) stays.
    pub fn set_screenshot_tried(&self, id: &str, head: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute(
                "INSERT INTO screenshots (preview_id, head, png, at, tried) VALUES (?, '', '', 0, ?) ON CONFLICT (preview_id) DO UPDATE SET tried = excluded.tried",
                params![id, head],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// The preview's screenshot: (when it was taken, the PNG).
    pub fn screenshot(&self, id: &str) -> Result<Option<(i64, Vec<u8>)>> {
        use base64::Engine as _;
        let row: Option<(i64, String)> = self.db.read(|c| c.query_row("SELECT at, png FROM screenshots WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        Ok(row.and_then(|(at, b64)| base64::engine::general_purpose::STANDARD.decode(b64).ok().map(|png| (at, png))))
    }

    /// The key screenshot links are signed with: made once, the same on every node.
    /// The password of the preview's SMTP sign-in (`SMTP_PASSWORD`, its id the user): a keyed
    /// hash only roll makes, so nothing needs storing and nobody else's code can send as it.
    pub fn mail_password(&self, id: &str) -> Result<String> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"smtp:");
        m.update(id.as_bytes());
        Ok(hex::encode(&m.finalize().into_bytes()[..16]))
    }

    /// A project's masking salt ([`crate::mask::Salt`]), derived from the store's key (kept sealed
    /// with the deployment key) as a preview's SMTP password is: nothing more is kept, every node
    /// derives the same one, and no project's says anything of another's. With no deployment key
    /// the store's key is this process's own, so a restart changes it (local development).
    pub fn mask_salt(&self, project: &str) -> Result<crate::mask::Salt> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"mask:");
        m.update(project.as_bytes());
        Ok(crate::mask::Salt::new(hex::encode(m.finalize().into_bytes())))
    }

    /// The token in a preview's OpenTelemetry intake's path (`…/otlp/{token}`), derived as its SMTP
    /// password is (nothing kept; a new signing key changes them all).
    pub fn trace_token(&self, id: &str) -> Result<String> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"otlp:");
        m.update(id.as_bytes());
        Ok(hex::encode(&m.finalize().into_bytes()[..16]))
    }

    /// The MAC an OAuth `state` roll wrapped is signed with ([`crate::oauth`]): the store's key,
    /// kept for that use alone.
    pub(crate) fn oauth_mac(&self) -> Result<roll_crypto::hmac::Hmac<roll_crypto::sha2::Sha256>> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"oauth-state\n");
        Ok(m)
    }

    /// The key a preview's own services call each other with through its gate
    /// (`ROLL_PREVIEW_KEY`, sent as `x-roll-preview-key`), derived as its SMTP password is from its
    /// id, how often it was rebuilt and whether its code is the repo's own: nothing kept, another
    /// preview's never opens this one, and a rebuild's services start with a new one while the
    /// old one stops at once. None for a
    /// preview being deleted, and for a fork's whose server reaches nothing outside roll
    /// (`egress_forks`): whoever wrote that code could carry the key out in a page a reviewer's
    /// browser leaves with, and then talk to their own code from outside, around the egress rule.
    pub fn service_key(&self, id: &str) -> Result<Option<String>> {
        use roll_crypto::hmac::Mac;
        let Ok(r) = self.row(id) else { return Ok(None) };
        if r.desired == crate::Desired::Deleted {
            return Ok(None);
        }
        if !r.trusted && self.settings(&r.project_id)?.egress_for(false) == crate::settings::EgressRule::Roll {
            return Ok(None);
        }
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"service:");
        m.update(id.as_bytes());
        m.update(b":");
        m.update(self.rebuilds(id)?.to_string().as_bytes());
        // Whose code holds it: one a fork's code had opens nothing once the preview is the
        // repo's own (nor the other way round).
        m.update(if r.trusted { b":repo" } else { b":fork" });
        Ok(Some(format!("rpk_{}", hex::encode(&m.finalize().into_bytes()[..16]))))
    }

    /// A browser run's way into preview `id` through roll's proxy, where roll's browser is a
    /// task of its own and comes in as a visitor does (docs/previews.md, "Checks on the fleet"):
    /// good until `until` (ms; at most [`BROWSER_KEY_MS`] from now) or until its run ends it
    /// ([`Store::end_browser_key`]), for this preview only, and for reading its pages (`GET`,
    /// `HEAD`) unless `writes` (a run that signs in first).
    ///
    /// Two things make it: a MAC, derived as [`Store::service_key`] is (so a rebuild's or a
    /// fork-turned-own preview's old key opens nothing), and a nonce of the run's own, kept only
    /// as its hash until the run is over, so a finished or abandoned run's key stops at once
    /// whatever time it had left.
    ///
    /// None for a preview being deleted, and for one whose code is held to roll's products
    /// (`egress: "roll"`, or a fork's under `egress_forks`): a browser that isn't inside the
    /// preview's network would run that code's pages with the internet.
    pub fn browser_key(&self, id: &str, until: i64, writes: bool) -> Result<Option<String>> {
        let Ok(r) = self.row(id) else { return Ok(None) };
        if r.desired == crate::Desired::Deleted {
            return Ok(None);
        }
        if self.settings(&r.project_id)?.egress_for(r.trusted) == crate::settings::EgressRule::Roll {
            return Ok(None);
        }
        let now = self.now_ms()?;
        let until = until.min(now + BROWSER_KEY_MS);
        let scope = if writes { 'w' } else { 'r' };
        let mut nonce = [0u8; 16];
        roll_crypto::random(&mut nonce);
        let nonce = hex::encode(nonce);
        let mac = self.browser_key_mac(&r, scope, until, &nonce)?;
        self.db.write(|c| {
            c.execute("DELETE FROM browser_runs WHERE expires_at < ?", [now])?;
            c.execute("INSERT INTO browser_runs (hash, preview_id, expires_at) VALUES (?, ?, ?) ON CONFLICT (hash) DO NOTHING", params![bypass_hash(&nonce), id, until])?;
            Ok::<_, Error>(())
        })?;
        Ok(Some(format!("rpb_{scope}{until}_{nonce}_{mac}")))
    }

    /// A `roll.toml` check's way into preview `id` (`preview = true`; docs/previews.md, "Your own
    /// tests on the preview"), sent as the bypass secret is (`x-roll-preview-bypass`): good until
    /// `until` (ms; at most [`CHECK_KEY_MS`] from now) or until its run ends it
    /// ([`Store::end_browser_key`]), for this preview only. Made as a browser run's is
    /// ([`Store::browser_key`]): a MAC a rebuild or a change of whose code it runs makes
    /// worthless, and a nonce of the run's own kept only as its hash.
    ///
    /// None for a preview being deleted, and for one that runs code from outside the repo: a
    /// fork's code would get what's sent to it, as the bypass secret's rule has it. The check is
    /// the repo's own code using the preview as a person would, so the project's egress rule
    /// doesn't hold it back.
    pub fn check_key(&self, id: &str, until: i64) -> Result<Option<String>> {
        let Ok(r) = self.row(id) else { return Ok(None) };
        if r.desired == crate::Desired::Deleted || !r.trusted {
            return Ok(None);
        }
        let now = self.now_ms()?;
        let until = until.min(now + CHECK_KEY_MS);
        let mut nonce = [0u8; 16];
        roll_crypto::random(&mut nonce);
        let nonce = hex::encode(nonce);
        let mac = self.browser_key_mac(&r, 'c', until, &nonce)?;
        self.db.write(|c| {
            c.execute("DELETE FROM browser_runs WHERE expires_at < ?", [now])?;
            c.execute("INSERT INTO browser_runs (hash, preview_id, expires_at) VALUES (?, ?, ?) ON CONFLICT (hash) DO NOTHING", params![bypass_hash(&nonce), id, until])?;
            Ok::<_, Error>(())
        })?;
        Ok(Some(format!("rpb_c{until}_{nonce}_{mac}")))
    }

    /// Whether `given` is a check's key for preview `id` that's still good ([`Store::check_key`]):
    /// its own time, its run still on, and the preview still the repo's own code. Asked at every
    /// request.
    pub fn check_key_opens(&self, id: &str, given: &str) -> bool {
        let Some(('c', until, nonce, mac)) = browser_key_parts(given) else { return false };
        let (Ok(now), Ok(r)) = (self.now_ms(), self.row(id)) else { return false };
        if now >= until || until - now > CHECK_KEY_MS || r.desired == crate::Desired::Deleted || !r.trusted {
            return false;
        }
        let Ok(want) = self.browser_key_mac(&r, 'c', until, nonce) else { return false };
        if mac.len() != want.len() || mac.bytes().zip(want.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) != 0 {
            return false;
        }
        let hash = bypass_hash(nonce);
        self.db.read(|c| c.query_row("SELECT 1 FROM browser_runs WHERE hash = ? AND preview_id = ? AND expires_at > ?", params![hash, id, now], |_| Ok(())).optional()).ok().flatten().is_some()
    }

    /// The run a browser's key (or a check's) was made for is over (it finished, failed or was
    /// given up): the key opens nothing from now on. Any key's, whoever holds it; one that isn't
    /// a key ends nothing.
    pub fn end_browser_key(&self, key: &str) {
        let Some((.., nonce, _)) = browser_key_parts(key) else { return };
        let hash = bypass_hash(nonce);
        if let Err(e) = self.db.write(|c| c.execute("DELETE FROM browser_runs WHERE hash = ?", [&hash]).map(|_| ()).map_err(Error::from)) {
            tracing::warn!(error = %e, "previews: ending a browser run's key (it ends with its time)");
        }
    }

    fn browser_key_mac(&self, r: &Row, scope: char, until: i64, nonce: &str) -> Result<String> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(format!("browser:{}:{}:{scope}:{until}:{nonce}", r.id, self.rebuilds(&r.id)?).as_bytes());
        // Whose code it was made for: one made while the preview was the repo's own opens
        // nothing once it's a fork's (nor the other way round).
        m.update(if r.trusted { b":repo" } else { b":fork" });
        Ok(hex::encode(&m.finalize().into_bytes()[..16]))
    }

    /// Whether `given` is a browser run's key for preview `id` that's still good ([`Store::browser_key`]),
    /// and for a request that isn't a read too (`write`). Asked at every request.
    pub fn browser_key_opens(&self, id: &str, given: &str, write: bool) -> bool {
        // A check's key (`c`) is a header's, never a cookie's.
        let Some((scope @ ('r' | 'w'), until, nonce, mac)) = browser_key_parts(given) else { return false };
        let (Ok(now), Ok(r)) = (self.now_ms(), self.row(id)) else { return false };
        // Its own time, and never more of it than a run's key is given.
        if now >= until || until - now > BROWSER_KEY_MS || (write && scope != 'w') || r.desired == crate::Desired::Deleted {
            return false;
        }
        // The rule it was made under, read again: a project that holds its code to roll's
        // products meanwhile ends its runs' keys.
        if !self.settings(&r.project_id).is_ok_and(|s| s.egress_for(r.trusted) != crate::settings::EgressRule::Roll) {
            return false;
        }
        let Ok(want) = self.browser_key_mac(&r, scope, until, nonce) else { return false };
        if mac.len() != want.len() || mac.bytes().zip(want.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) != 0 {
            return false;
        }
        // And its run is still on: this preview's, by the nonce's hash.
        let hash = bypass_hash(nonce);
        self.db.read(|c| c.query_row("SELECT 1 FROM browser_runs WHERE hash = ? AND preview_id = ? AND expires_at > ?", params![hash, id, now], |_| Ok(())).optional()).ok().flatten().is_some()
    }

    /// A preview's service's address for roll's OIDC issuer (`ROLL_OIDC_URL`), derived from its id
    /// and name with the store's key: one service's never gets another's tokens.
    pub fn oidc_token(&self, id: &str, service: &str) -> Result<String> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"oidc:");
        m.update(id.as_bytes());
        m.update(b":");
        m.update(service.as_bytes());
        Ok(hex::encode(&m.finalize().into_bytes()[..16]))
    }

    /// The signature of an unsubscribe link's `parts` (`notes` mail's one-click link), derived
    /// from the store's key as a preview's SMTP password is: every node checks it, nothing kept.
    pub fn unsubscribe_mac(&self, parts: &[&str]) -> Result<String> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        m.update(b"unsubscribe:");
        for p in parts {
            m.update(p.as_bytes());
            m.update(b"\n");
        }
        Ok(hex::encode(m.finalize().into_bytes()))
    }

    /// Whether `user`/`password` are a live preview's SMTP sign-in (compared in constant time).
    pub fn mail_signs_in(&self, user: &str, password: &str) -> Result<bool> {
        let Ok(r) = self.row(user) else { return Ok(false) };
        if r.desired == crate::Desired::Deleted {
            return Ok(false);
        }
        Ok(crate::runtime::same(&self.mail_password(&r.id)?, password))
    }

    /// `by` resolved a note left on the preview's page (its review's id): the page stops listing
    /// it. Resolving one already resolved changes nothing (`false`).
    pub fn resolve_note(&self, preview: &str, review: &str, by: &str) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let n = c.execute("INSERT INTO resolved_notes (preview_id, review_id, by, at) VALUES (?, ?, ?, ?) ON CONFLICT (preview_id, review_id) DO NOTHING", params![preview, review, by, now])?;
            // Its session replay goes with it: nothing shows it once the note is dealt with.
            c.execute("DELETE FROM note_recordings WHERE preview_id = ? AND note_id = ?", params![preview, review])?;
            prune_replay_assets(c, Pruned::Preview(preview))?;
            Ok::<_, Error>(n > 0)
        })
    }

    /// Set note `review`'s assignee (an account, `usr_…`) and priority on preview `preview`, each
    /// `None` left as it is and `Some(None)` cleared, in one write: what was kept before, and
    /// what is now. `tell` (a subject and a text) is the mail to an assignee the note wasn't
    /// assigned to before, queued in the same write ([`Self::claim_tells`]): once per assignment,
    /// so a second node's same request, or one that only moves the priority, queues nothing, and
    /// mail still queued for whoever it was assigned to before is dropped.
    pub fn assign_note(&self, preview: &str, review: &str, by: &str, assignee: Option<Option<&str>>, priority: Option<Option<crate::notes::Priority>>, tell: Option<(&str, &str)>) -> Result<(Assigned, Assigned)> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let was: Assigned = c
                .query_row("SELECT assignee, priority FROM note_assign WHERE preview_id = ? AND review_id = ?", params![preview, review], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)))
                .optional()?
                .map(|(a, p)| (a, p.as_deref().and_then(crate::notes::Priority::parse)))
                .unwrap_or_default();
            let now_is: Assigned = (assignee.map_or_else(|| was.0.clone(), |a| a.map(str::to_string)), priority.unwrap_or(was.1));
            if now_is == was {
                return Ok::<_, Error>((was, now_is));
            }
            c.execute(
                "INSERT INTO note_assign (preview_id, review_id, assignee, priority, by, at) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, review_id) DO UPDATE SET assignee = excluded.assignee, priority = excluded.priority, by = excluded.by, at = excluded.at",
                params![preview, review, now_is.0, now_is.1.map(crate::notes::Priority::as_str), by, now],
            )?;
            if now_is.0 != was.0 {
                let key = format!("assigned:{review}");
                c.execute("DELETE FROM note_tells WHERE preview_id = ? AND review_id = ?", params![preview, key])?;
                if let (Some(to), Some((subject, text))) = (&now_is.0, tell) {
                    c.execute(
                        "INSERT INTO note_tells (id, preview_id, review_id, to_handle, subject, text, next_at, why) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                        params![format!("tel_{}", &new_token()[..12]), preview, key, to, subject, text, now, crate::notes::Why::Assigned.as_str()],
                    )?;
                }
            }
            Ok((was, now_is))
        })
    }

    /// The assignee (an account) and priority kept for `previews`' notes, by `(preview, note)`,
    /// in one read (200 previews at a time).
    pub fn assigned_notes_of(&self, previews: &[String]) -> Result<std::collections::HashMap<(String, String), Assigned>> {
        let mut out = std::collections::HashMap::new();
        for chunk in previews.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let kept: Vec<(String, String, Option<String>, Option<String>)> =
                self.db.read(|c| c.query(&format!("SELECT preview_id, review_id, assignee, priority FROM note_assign WHERE preview_id IN ({marks})"), chunk, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
            out.extend(kept.into_iter().map(|(p, n, a, pr)| ((p, n), (a, pr.as_deref().and_then(crate::notes::Priority::parse)))));
        }
        Ok(out)
    }

    /// The notes made work items that nobody has resolved, on a change's preview: (preview,
    /// note, change, the item's number). `numbers`: only those of items with these numbers.
    pub fn open_note_work(&self, numbers: Option<&[u64]>) -> Result<Vec<(String, String, String, u64)>> {
        const OPEN: &str = "SELECT w.preview_id, w.review_id, p.change_id, w.number FROM note_work w JOIN previews p ON p.id = w.preview_id \
             WHERE w.number > 0 AND p.change_id IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM resolved_notes r WHERE r.preview_id = w.preview_id AND r.review_id = w.review_id)";
        let read = |only: &str, args: Vec<i64>| -> Result<Vec<(String, String, String, i64)>> {
            Ok(self.db.read(|c| c.query(&format!("{OPEN}{only} ORDER BY w.at"), &args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?)
        };
        let rows = match numbers {
            None => read("", Vec::new())?,
            Some(numbers) => {
                let mut rows = Vec::new();
                for chunk in numbers.chunks(200) {
                    let marks = vec!["?"; chunk.len()].join(", ");
                    rows.extend(read(&format!(" AND w.number IN ({marks})"), chunk.iter().map(|n| *n as i64).collect())?);
                }
                rows
            }
        };
        Ok(rows.into_iter().map(|(p, n, c, num)| (p, n, c, num as u64)).collect())
    }

    /// A note or a reply left on a preview of no change (`body` in a comment review's shape),
    /// kept as the preview's own: its id (`pvn_…`). At most [`OWN_NOTES_MAX`] a preview. Its
    /// `note` event (`event`, the note's id added) is recorded in the same write.
    pub fn add_own_note(&self, preview: &str, body: &str, by: &str, outside: bool, event: &crate::notes::NoteEvent) -> Result<String> {
        let now = self.now_ms()?;
        let id = format!("pvn_{}", new_token());
        let data = event.data(&id);
        self.db.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM own_notes WHERE preview_id = ?", [preview], |r| r.get(0))?;
            if n >= OWN_NOTES_MAX {
                return Err(Error::Conflict(format!("a preview keeps {OWN_NOTES_MAX} notes and replies at most")));
            }
            let project: String = c.query_row("SELECT project_id FROM previews WHERE id = ?", [preview], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no preview {preview}")))?;
            c.execute("INSERT INTO own_notes (preview_id, id, by, body, at, outside) VALUES (?, ?, ?, ?, ?, ?)", params![preview, id, by, body, now, outside as i64])?;
            emit(c, now, "note", &project, preview, None, &data)?;
            Ok::<_, Error>(())
        })?;
        self.events_written();
        Ok(id)
    }

    /// The `note` event of review `review` just made on a change's preview `preview` (roll code
    /// keeps the note: this only tells the feed). Once a review.
    pub fn emit_note(&self, preview: &str, review: &str, event: &crate::notes::NoteEvent) -> Result<()> {
        let now = self.now_ms()?;
        let data = event.data(review);
        self.db.write(|c| {
            let Some((project, change)) = c.query_row("SELECT project_id, change_id FROM previews WHERE id = ?", [preview], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).optional()? else { return Ok(()) };
            let had = c.query_row("SELECT 1 FROM events WHERE preview_id = ? AND kind = 'note' AND data = ?", params![preview, data.to_string()], |_| Ok(())).optional()?;
            if had.is_none() {
                emit(c, now, "note", &project, preview, change.as_deref(), &data)?;
            }
            Ok::<_, Error>(())
        })?;
        self.events_written();
        Ok(())
    }

    /// Who pushed each of `pushes`' branches last, as roll code said (one write for them all);
    /// a branch not pushed for [`PUSHERS_KEEP_MS`] is forgotten.
    pub fn note_pushes(&self, pushes: &[crate::ports::BranchPush]) -> Result<()> {
        if pushes.is_empty() {
            return Ok(());
        }
        let now = self.now_ms()?;
        self.db.write(|c| {
            for p in pushes {
                c.execute(
                    "INSERT INTO branch_pushers (repo, branch, pusher, at) VALUES (?, ?, ?, ?) ON CONFLICT (repo, branch) DO UPDATE SET pusher = excluded.pusher, at = excluded.at",
                    params![p.repo, p.branch, p.pusher, now],
                )?;
            }
            c.execute("DELETE FROM branch_pushers WHERE at < ?", [now - PUSHERS_KEEP_MS])?;
            Ok::<_, Error>(())
        })
    }

    /// Who last pushed `branch` of `repo` in roll code, if it's said so lately.
    pub fn branch_pusher(&self, repo: &str, branch: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT pusher FROM branch_pushers WHERE repo = ? AND branch = ?", [repo, branch], |r| r.get(0)).optional())?)
    }

    /// The notes and replies kept by `previews` themselves ([`Store::add_own_note`]), as comments
    /// by preview, oldest first: 200 previews a read.
    pub fn own_notes_of(&self, previews: &[String]) -> Result<std::collections::HashMap<String, Vec<crate::notes::Comment>>> {
        let mut out: std::collections::HashMap<String, Vec<crate::notes::Comment>> = std::collections::HashMap::new();
        for chunk in previews.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let rows: Vec<(String, crate::notes::Comment)> = self.db.read(|c| {
                c.query(&format!("SELECT preview_id, id, by, body, at, outside FROM own_notes WHERE preview_id IN ({marks}) ORDER BY at, id"), chunk, |r| {
                    // Said in roll by a signed-in person (their handle); not a guest's, a token's
                    // (`token:…`) or the operator's.
                    let (by, outside): (String, bool) = (r.get(2)?, r.get::<_, i64>(5)? != 0);
                    let person = !outside && !by.contains(':') && by != OPERATOR;
                    Ok((r.get(0)?, crate::notes::Comment { id: r.get(1)?, by, body: r.get(3)?, at: r.get(4)?, outside, person }))
                })
            })?;
            for (preview, comment) in rows {
                out.entry(preview).or_default().push(comment);
            }
        }
        Ok(out)
    }

    /// The notes resolved on a preview's page (their reviews' ids).
    /// The notes made work items, by note: (number, where it's shown). One still being made
    /// isn't one.
    pub fn note_work(&self, preview: &str) -> Result<std::collections::HashMap<String, (u64, String)>> {
        let rows: Vec<(String, i64, String)> = self.db.read(|c| c.query("SELECT review_id, number, url FROM note_work WHERE preview_id = ? AND number > 0", [preview], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        Ok(rows.into_iter().map(|(n, num, url)| (n, (num as u64, url))).collect())
    }

    /// Who makes note `review`'s work item, decided in one write: this caller (a row of its
    /// own, number 0 until it's made; one a crash left over a minute ago is taken over), or the
    /// item already made, or `Busy` while another caller makes it.
    pub fn claim_note_work(&self, preview: &str, review: &str, by: &str) -> Result<NoteWorkClaim> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let row: Option<(i64, String, i64)> = c.query_row("SELECT number, url, at FROM note_work WHERE preview_id = ? AND review_id = ?", params![preview, review], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            Ok::<_, Error>(match row {
                Some((number, url, _)) if number > 0 => NoteWorkClaim::Made(number as u64, url),
                Some((_, _, at)) if now - at < 60_000 => NoteWorkClaim::Busy,
                Some(_) => {
                    c.execute("UPDATE note_work SET by = ?, at = ? WHERE preview_id = ? AND review_id = ? AND number = 0", params![by, now, preview, review])?;
                    NoteWorkClaim::Mine
                }
                None => {
                    c.execute("INSERT INTO note_work (preview_id, review_id, number, url, by, at) VALUES (?, ?, 0, '', ?, ?) ON CONFLICT (preview_id, review_id) DO NOTHING", params![preview, review, by, now])?;
                    NoteWorkClaim::Mine
                }
            })
        })
    }

    /// Note `review`'s work item made (`number`), or, with `None`, not: `by`'s claim let go (one
    /// another caller took over since stays theirs).
    pub fn set_note_work(&self, preview: &str, review: &str, by: &str, made: Option<(u64, &str)>) -> Result<()> {
        self.db.write(|c| {
            match made {
                Some((number, url)) => c.execute("UPDATE note_work SET number = ?, url = ? WHERE preview_id = ? AND review_id = ?", params![number as i64, url, preview, review])?,
                None => c.execute("DELETE FROM note_work WHERE preview_id = ? AND review_id = ? AND number = 0 AND by = ?", params![preview, review, by])?,
            };
            Ok::<_, Error>(())
        })
    }

    /// [`Store::resolved_notes`] for many previews in one read (200 at a time): `(preview, note)`.
    pub fn resolved_notes_of(&self, previews: &[String]) -> Result<std::collections::HashSet<(String, String)>> {
        let mut out = std::collections::HashSet::new();
        for chunk in previews.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            out.extend(self.db.read(|c| c.query(&format!("SELECT preview_id, review_id FROM resolved_notes WHERE preview_id IN ({marks})"), chunk, |r| Ok((r.get(0)?, r.get(1)?))))?);
        }
        Ok(out)
    }

    /// [`Store::note_work`] and [`Store::cropped_notes`] for many previews in two reads (200 at a
    /// time), by `(preview, note)`: the item made of a note, and how its picture was taken.
    #[allow(clippy::type_complexity)]
    pub fn note_extras_of(&self, previews: &[String]) -> Result<(std::collections::HashMap<(String, String), (u64, String)>, std::collections::HashMap<(String, String), Cropped>)> {
        let (mut work, mut crops) = (std::collections::HashMap::new(), std::collections::HashMap::new());
        for chunk in previews.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let made: Vec<(String, String, i64, String)> =
                self.db.read(|c| c.query(&format!("SELECT preview_id, review_id, number, url FROM note_work WHERE number > 0 AND preview_id IN ({marks})"), chunk, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
            work.extend(made.into_iter().map(|(p, n, number, url)| ((p, n), (number as u64, url))));
            let taken: Vec<(String, String, Cropped)> =
                self.db.read(|c| c.query(&format!("SELECT preview_id, note_id, seen, own FROM note_crops WHERE preview_id IN ({marks})"), chunk, |r| Ok((r.get(0)?, r.get(1)?, (r.get(2)?, r.get(3)?)))))?;
            crops.extend(taken.into_iter().map(|(p, n, c)| ((p, n), c)));
        }
        Ok((work, crops))
    }

    pub fn resolved_notes(&self, preview: &str) -> Result<std::collections::HashSet<String>> {
        let ids: Vec<String> = self.db.read(|c| c.query("SELECT review_id FROM resolved_notes WHERE preview_id = ?", [preview], |r| r.get(0)))?;
        Ok(ids.into_iter().collect())
    }

    /// A caught message, kept with its preview: its last 50, at most [`MAIL_BYTES`] of them in
    /// all (the oldest go first), so a preview's code can't fill the store.
    pub fn keep_mail(&self, preview: &str, mail: &crate::mail::Mail) -> Result<()> {
        use base64::Engine as _;
        let now = self.now_ms()?;
        let id = format!("ml_{}", &new_token()[..16]);
        let to = serde_json::to_string(&mail.to).unwrap_or_else(|_| "[]".into());
        let raw = base64::engine::general_purpose::STANDARD.encode(&mail.raw);
        self.db.write(|c| {
            c.execute(
                "INSERT INTO mail (id, preview_id, at, sender, recipients, subject, size, raw) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, preview, now, mail.from, to, mail.subject(), mail.raw.len() as i64, raw],
            )?;
            c.execute(
                "DELETE FROM mail WHERE preview_id = ? AND id NOT IN (SELECT id FROM mail WHERE preview_id = ? ORDER BY at DESC, id DESC LIMIT 50)",
                params![preview, preview],
            )?;
            let kept: Vec<(String, i64)> = c.query("SELECT id, size FROM mail WHERE preview_id = ? ORDER BY at DESC, id DESC", [preview], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut total = 0i64;
            for (mid, size) in kept {
                total += size;
                if total > MAIL_BYTES {
                    c.execute("DELETE FROM mail WHERE id = ?", [mid.as_str()])?;
                }
            }
            Ok::<_, Error>(())
        })
    }

    /// A write `preview`'s service took, kept sealed with the deployment key, bound to its preview
    /// and row: its last [`WRITES_KEPT`], [`WRITES_BYTES`] of bodies in all (the oldest go first).
    /// Nothing is kept without the key, or for a body over [`WRITE_BODY_MAX`].
    pub fn keep_write(&self, preview: &str, w: &KeptWrite) -> Result<()> {
        use base64::Engine as _;
        let Some(sealer) = self.sealer.get() else { return Ok(()) };
        let size = base64::engine::general_purpose::STANDARD.decode(&w.body).map(|b| b.len()).unwrap_or(usize::MAX);
        if size > WRITE_BODY_MAX {
            return Ok(());
        }
        let now = self.now_ms()?;
        let id = format!("wr_{}", &new_token()[..16]);
        let plain = serde_json::to_string(&KeptWrite { at: 0, service: String::new(), ..w.clone() }).map_err(|e| Error::Internal(e.to_string()))?;
        let sealed = sealer.seal(&write_aad(preview, &id), &plain);
        self.db.write(|c| {
            c.execute("INSERT INTO replay_writes (id, preview_id, at, service, size, sealed) VALUES (?, ?, ?, ?, ?, ?)", params![id, preview, now, w.service, size as i64, sealed])?;
            let kept: Vec<(String, i64)> = c.query("SELECT id, size FROM replay_writes WHERE preview_id = ? ORDER BY at DESC, id DESC", [preview], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let (mut n, mut total) = (0i64, 0i64);
            for (wid, size) in kept {
                n += 1;
                total += size;
                if n > WRITES_KEPT || total > WRITES_BYTES {
                    c.execute("DELETE FROM replay_writes WHERE id = ?", [wid.as_str()])?;
                }
            }
            Ok::<_, Error>(())
        })
    }

    /// The writes `preview` kept, oldest first (one that doesn't open with this key is left out).
    pub fn kept_writes(&self, preview: &str) -> Result<Vec<KeptWrite>> {
        let rows: Vec<(String, i64, String, String)> = self.db.read(|c| c.query("SELECT id, at, service, sealed FROM replay_writes WHERE preview_id = ? ORDER BY at, id", [preview], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
        let Some(sealer) = self.sealer.get() else { return Ok(Vec::new()) };
        Ok(rows
            .into_iter()
            .filter_map(|(id, at, service, sealed)| {
                let w: KeptWrite = serde_json::from_str(&sealer.open(&write_aad(preview, &id), &sealed)?).ok()?;
                Some(KeptWrite { at, service, ..w })
            })
            .collect())
    }

    /// Every write `preview` kept, gone (`replay_writes` turned off).
    pub fn drop_writes(&self, preview: &str) -> Result<()> {
        self.db.write(|c| c.execute("DELETE FROM replay_writes WHERE preview_id = ?", [preview]).map(drop).map_err(Error::from))
    }

    /// The preview's caught mail, newest first (without the messages).
    pub fn mails(&self, preview: &str) -> Result<Vec<crate::CaughtMail>> {
        type Raw = (String, i64, String, String, Option<String>, i64);
        let rows: Vec<Raw> = self.db.read(|c| {
            c.query("SELECT id, at, sender, recipients, subject, size FROM mail WHERE preview_id = ? ORDER BY at DESC, id DESC", [preview], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
        })?;
        Ok(rows
            .into_iter()
            .map(|(id, at, from, to, subject, size)| crate::CaughtMail { id, at, from, to: serde_json::from_str(&to).unwrap_or_default(), subject, size })
            .collect())
    }

    /// One caught message as it was sent.
    pub fn mail_raw(&self, preview: &str, id: &str) -> Result<Option<Vec<u8>>> {
        use base64::Engine as _;
        let raw: Option<String> = self.db.read(|c| c.query_row("SELECT raw FROM mail WHERE preview_id = ? AND id = ?", [preview, id], |r| r.get(0)).optional())?;
        Ok(raw.and_then(|r| base64::engine::general_purpose::STANDARD.decode(r).ok()))
    }

    /// The screenshot links' key: kept sealed with the deployment key, shared by the fleet; with no
    /// key, this process's own, never written (its links stop at a restart: local development).
    fn signing_key(&self) -> Result<Vec<u8>> {
        if let Some(k) = self.signing.get() {
            return Ok(k.clone());
        }
        let mut raw = [0u8; 32];
        roll_crypto::random(&mut raw);
        let fresh = hex::encode(raw);
        let Some(sealer) = self.sealer.get() else {
            // A key from before in the clear goes.
            self.db.write_erasing(|c| c.execute("DELETE FROM keys WHERE name = 'screenshots' AND value NOT LIKE 'v1:%'", ()).map(drop).map_err(Error::from))?;
            return Ok(self.signing.get_or_init(|| raw.to_vec()).clone());
        };
        let sealed = sealer.seal(SIGNING_AAD, &fresh);
        self.db.write(|c| {
            c.execute("INSERT INTO keys (name, value) VALUES ('screenshots', ?) ON CONFLICT (name) DO NOTHING", [sealed.as_str()])?;
            Ok::<_, Error>(())
        })?;
        let v: String = self.db.read(|c| c.query_row("SELECT value FROM keys WHERE name = 'screenshots'", (), |r| r.get(0)))?;
        let v = if v.starts_with("v1:") { sealer.open(SIGNING_AAD, &v).ok_or_else(|| Error::Internal("the screenshot links' key doesn't open with this ROLL_SECRET_KEY".into()))? } else { v };
        let key = hex::decode(v).map_err(|e| Error::Internal(format!("the screenshot key: {e}")))?;
        Ok(self.signing.get_or_init(|| key).clone())
    }

    /// A link to the preview's screenshot anyone can open until it expires (30 days after it was
    /// taken): `(expiry in ms, signature)`. `None` when there's no screenshot.
    pub fn screenshot_link(&self, id: &str) -> Result<Option<(i64, String)>> {
        self.link(id, None)
    }

    /// The same for where its page differs from the baseline's (`diff=base`): its own signature,
    /// so a screenshot's link can't be turned into the diff's or back.
    pub fn diff_link(&self, id: &str) -> Result<Option<(i64, String)>> {
        self.link(id, Some("diff=base"))
    }

    /// The same for a note's crop (`note=<id>`): its own signature per note.
    pub fn note_crop_link(&self, id: &str, note: &str) -> Result<Option<(i64, String)>> {
        if !note_id_ok(note) {
            return Ok(None);
        }
        self.link(id, Some(&format!("note={note}")))
    }

    fn link(&self, id: &str, variant: Option<&str>) -> Result<Option<(i64, String)>> {
        match self.screenshot_at(id)? {
            Some(at) => self.link_at(id, at, variant).map(Some),
            None => Ok(None),
        }
    }

    /// The link to the screenshot taken at `at`.
    fn link_at(&self, id: &str, at: i64, variant: Option<&str>) -> Result<(i64, String)> {
        use roll_crypto::hmac::Mac;
        let exp = at + SCREENSHOT_LINK_MS;
        Ok((exp, hex::encode(self.link_mac(id, exp, variant)?.finalize().into_bytes())))
    }

    /// Whether `sig` is the screenshot link's signature for `exp`, it hasn't expired, it's for the
    /// screenshot there is now (a link names one screenshot: `exp` is 30 days after it was taken),
    /// and the preview is still public and live.
    pub fn screenshot_link_ok(&self, id: &str, exp: i64, sig: &str, variant: Option<&str>) -> Result<bool> {
        use roll_crypto::hmac::Mac;
        let Ok(sig) = hex::decode(sig) else { return Ok(false) };
        if exp <= self.now_ms()? || self.link_mac(id, exp, variant)?.verify_slice(&sig).is_err() {
            return Ok(false);
        }
        if self.screenshot_at(id)? != Some(exp - SCREENSHOT_LINK_MS) {
            return Ok(false);
        }
        let Ok(row) = self.row(id) else { return Ok(false) };
        Ok(row.desired == Desired::Active && self.settings(&row.project_id)?.access == crate::settings::Access::Public)
    }

    fn link_mac(&self, id: &str, exp: i64, variant: Option<&str>) -> Result<roll_crypto::hmac::Hmac<roll_crypto::sha2::Sha256>> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        // A plain screenshot's message is what it always was, so links already posted still work.
        match variant {
            None => m.update(format!("screenshot\n{id}\n{exp}").as_bytes()),
            Some(v) => m.update(format!("screenshot\n{id}\n{exp}\n{v}").as_bytes()),
        }
        Ok(m)
    }

    fn screenshot_at(&self, id: &str) -> Result<Option<i64>> {
        Ok(self.db.read(|c| c.query_row("SELECT at FROM screenshots WHERE preview_id = ? AND png <> ''", [id], |r| r.get(0)).optional())?)
    }

    /// No schema changes shown (the head they were read at stays, so they're read again).
    /// The project's other open changes' previews whose schema changes touch a table `r`'s do
    /// (PlanetScale flags deploy requests that conflict): each one's id, branch and those tables,
    /// 5 previews and 5 tables each at most. A default branch's preview has none.
    fn schema_overlaps(&self, r: &Row, mine: Option<&[String]>) -> Result<Vec<crate::SchemaOverlap>> {
        let Some(mine) = mine.filter(|_| r.change_id.is_some()) else { return Ok(Vec::new()) };
        let tables = crate::schema::tables_touched(mine);
        if tables.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        // Its own repo's: a pull request's comment never names another repo's branch or tables.
        for o in self.rows(Some(&r.project_id))?.into_iter().filter(|o| o.id != r.id && o.repo == r.repo && o.change_id.is_some() && o.desired == crate::Desired::Active) {
            let (theirs, _, _) = self.release_facts(&o.id)?;
            let both: Vec<String> = crate::schema::tables_touched(theirs.as_deref().unwrap_or_default()).intersection(&tables).take(5).cloned().collect();
            if !both.is_empty() {
                out.push(crate::SchemaOverlap { preview: o.id.clone(), branch: o.branch.clone().unwrap_or_default(), tables: both });
                if out.len() == 5 {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn clear_schema_changes(&self, id: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE previews SET schema_changes = NULL, schema_risks = NULL WHERE id = ? AND schema_changes IS NOT NULL", [id])?;
            Ok::<_, Error>(())
        })
    }

    /// What the release last did, in one read: the schema's changes and how long it took.
    /// The schema's changes and their risks, and the release's run.
    fn release_facts(&self, id: &str) -> Result<ReleaseFacts> {
        type Raw = (Option<String>, Option<String>, Option<String>, Option<i64>, Option<i64>);
        let raw: Option<Raw> = self.db.read(|c| {
            c.query_row("SELECT schema_changes, schema_risks, released, release_ms, prev_release_ms FROM previews WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).optional()
        })?;
        let Some((changes, risks, head, ms, before)) = raw else { return Ok((None, Vec::new(), None)) };
        let locks = |head: &str| self.runtime_fact::<crate::ReleaseLocksAt>(id, "release_locks").ok().flatten().filter(|l| l.head == head).map(|l| l.locks).unwrap_or_default();
        let run = head.zip(ms).map(|(head, ms)| crate::ReleaseRun { locks: locks(&head), head, ms, before_ms: before });
        Ok((changes.and_then(|j| serde_json::from_str(&j).ok()), risks.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(), run))
    }

    /// A preview's access token, and whether its project requires it.
    pub fn access(&self, id: &str) -> Result<Option<Access>> {
        type Raw = (Option<String>, String, Option<String>, bool, Option<String>, Option<i64>);
        let row: Option<Raw> = self.db.read(|c| {
            c.query_row(
                "SELECT p.token, p.project_id, b.hash, p.trusted, b.maker, b.maker_checked FROM previews p LEFT JOIN bypass b ON b.project_id = p.project_id WHERE p.id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()
        })?;
        let Some((token, project, bypass, trusted, bypass_maker, bypass_checked)) = row else { return Ok(None) };
        let mode = self.settings(&project)?.access;
        // A fork's preview never opens to the project's secret: CI that visits it would hand the
        // secret to the fork's code.
        Ok(Some(Access { token: token.unwrap_or_default(), mode, bypass: bypass.filter(|_| trusted), project, bypass_maker, bypass_checked: bypass_checked.unwrap_or(0) }))
    }

    /// A new bypass secret for `project`'s private previews (replacing any): returned once,
    /// kept only as its SHA-256 (`rpb_…`, a roll secret leak scanning finds; one made before
    /// checksums still works until rotated). `by`: who made it, by their handle; `maker`: who
    /// they are (`usr_…`; none for the operator), whose rights it works at from now on.
    pub fn rotate_bypass(&self, project: &str, by: &str, maker: Option<&str>) -> Result<(String, i64)> {
        let secret = roll_auth::credentials::new_secret("rpb_");
        let (hash, now) = (bypass_hash(&secret), self.now_ms()?);
        self.db.write(|c| {
            c.execute(
                "INSERT INTO bypass (project_id, hash, created_at, created_by, maker, maker_checked) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (project_id) DO UPDATE SET hash = excluded.hash, created_at = excluded.created_at, created_by = excluded.created_by, maker = excluded.maker, maker_checked = excluded.maker_checked",
                params![project, hash, now, by, maker, now],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok((secret, now))
    }

    /// Deletes the bypass secret this is, if it's a live one: the project whose it was.
    pub fn delete_bypass_by_secret(&self, secret: &str) -> Result<Option<String>> {
        let hash = bypass_hash(secret);
        self.db.write(|c| {
            let Some(project) = c.query_row("SELECT project_id FROM bypass WHERE hash = ?", [hash.as_str()], |r| r.get::<_, String>(0)).optional()? else { return Ok(None) };
            c.execute("DELETE FROM bypass WHERE project_id = ? AND hash = ?", [project.as_str(), hash.as_str()])?;
            Ok::<_, Error>(Some(project))
        })
    }

    pub fn delete_bypass(&self, project: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM bypass WHERE project_id = ?", [project])?;
            Ok::<_, Error>(())
        })
    }

    // ── flows: a project's recorded sessions replayed as regression tests ──

    /// A new flow in `project`: 409 for a name it has, past [`crate::flows::MAX_FLOWS`], or past
    /// [`crate::flows::MAX_FLOW_PAGES`] checkpoints in all. Its typed values (a flow made from a
    /// Playwright test's, given as it's made) are sealed as an edit's are; what an edit is held to
    /// (`recorded`) keeps none.
    pub fn create_flow(&self, project: &str, name: &str, page: &str, steps: &[crate::flows::FlowStep], from: &crate::flows::FlowFrom, by: &str) -> Result<crate::flows::Flow> {
        use crate::flows::FlowStep;
        let (id, now) = (format!("pvf_{}", crate::new_id()), self.now_ms()?);
        let recorded: Vec<FlowStep> = steps.iter().map(|s| if let FlowStep::Type(sel, _) = s { FlowStep::Type(sel.clone(), None) } else { s.clone() }).collect();
        let (steps_json, recorded_json, source) = (json_of(&self.seal_flow_values(project, &id, steps)?)?, json_of(&recorded)?, json_of(from)?);
        self.db.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM flows WHERE project_id = ?", [project], |r| r.get(0))?;
            if n as usize >= crate::flows::MAX_FLOWS {
                return Err(Error::Conflict(format!("the project has {} flows: delete one first", crate::flows::MAX_FLOWS)));
            }
            let others: Vec<String> = c.query("SELECT steps FROM flows WHERE project_id = ?", [project], |r| r.get(0))?;
            checkpoints_fit(&others, steps)?;
            if c.query_row("SELECT 1 FROM flows WHERE project_id = ? AND name = ?", [project, name], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                return Err(Error::Conflict(format!("the project has a flow named {name}")));
            }
            c.execute(
                "INSERT INTO flows (id, project_id, name, page, steps, recorded, source, by, at, version) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1)",
                params![id, project, name, page, steps_json, recorded_json, source, by, now],
            )?;
            c.execute("INSERT INTO flow_log (project_id, flow_id, name, what, by, at, version) VALUES (?, ?, ?, 'made', ?, ?, 1)", params![project, id, name, by, now])?;
            Ok(())
        })?;
        self.flow(project, &id)?.ok_or_else(|| Error::Internal("a flow just made is gone".into()))
    }

    /// `project`'s flows, by name, their typed values opened.
    pub fn flows(&self, project: &str) -> Result<Vec<crate::flows::Flow>> {
        let flows = self.db.read(|c| c.query(&format!("SELECT {FLOW_COLUMNS} FROM flows WHERE project_id = ? ORDER BY name"), [project], flow_row))?;
        Ok(flows.into_iter().map(|f| self.open_flow(project, f)).collect())
    }

    pub fn flow(&self, project: &str, id: &str) -> Result<Option<crate::flows::Flow>> {
        let flow = self.db.read(|c| c.query_row(&format!("SELECT {FLOW_COLUMNS} FROM flows WHERE project_id = ? AND id = ?"), [project, id], flow_row).optional())?;
        Ok(flow.map(|f| self.open_flow(project, f)))
    }

    /// A flow's typed values as kept: each sealed with the deployment key, bound to the project,
    /// the flow, the step and its field ([`SEALED_VALUE`] first). None is kept in the clear: with
    /// no key, a value is refused (and there's no recording to make a flow from either). A `$NAME`
    /// (a variable of the preview's, read at each run) is no value of its own and stays as it is.
    fn seal_flow_values(&self, project: &str, id: &str, steps: &[crate::flows::FlowStep]) -> Result<Vec<crate::flows::FlowStep>> {
        use crate::flows::FlowStep;
        steps
            .iter()
            .enumerate()
            .map(|(i, s)| match s {
                FlowStep::Type(sel, Some(v)) if crate::settings::var_ref(v).is_none() => {
                    let sealer = self.sealer.get().ok_or_else(|| Error::BadRequest("a flow's typed values are kept sealed, and roll has no deployment key here".into()))?;
                    Ok(FlowStep::Type(sel.clone(), Some(format!("{SEALED_VALUE}{}", sealer.seal(&flow_value_aad(project, id, i, sel), v)))))
                }
                other => Ok(other.clone()),
            })
            .collect()
    }

    /// A flow with its typed values opened; one that doesn't open with this key is no value
    /// (the flow stops before it, as before one was given).
    fn open_flow(&self, project: &str, mut f: crate::flows::Flow) -> crate::flows::Flow {
        use crate::flows::FlowStep;
        let sealer = self.sealer.get();
        for (i, s) in f.steps.iter_mut().enumerate() {
            if let FlowStep::Type(sel, value) = s
                && let Some(sealed) = value.as_deref().and_then(|v| v.strip_prefix(SEALED_VALUE))
            {
                *value = sealer.and_then(|k| k.open(&flow_value_aad(project, &f.id, i, sel), sealed));
            }
        }
        f.to_give = f.steps.iter().filter(|s| matches!(s, FlowStep::Type(_, None))).count();
        f
    }

    /// A flow renamed or given new steps (checked by the caller), its version raised: 404 for one
    /// the project hasn't, 409 when `version` isn't its own, the name is another's, or its
    /// checkpoints would take the project's past [`crate::flows::MAX_FLOW_PAGES`].
    pub fn update_flow(&self, project: &str, id: &str, name: Option<&str>, steps: Option<&[crate::flows::FlowStep]>, version: Option<i64>, by: &str) -> Result<crate::flows::Flow> {
        let now = self.now_ms()?;
        let new_steps = steps.map(<[crate::flows::FlowStep]>::to_vec);
        let steps = steps.map(|s| self.seal_flow_values(project, id, s)).transpose()?;
        let steps = steps.as_deref().map(json_of).transpose()?;
        self.db.write(|c| {
            let Some((old_name, at)) = c.query_row("SELECT name, version FROM flows WHERE project_id = ? AND id = ?", [project, id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional()? else {
                return Err(Error::NotFound("no such flow".into()));
            };
            if version.is_some_and(|v| v != at) {
                return Err(Error::Conflict(format!("the flow changed since (version {at}): read it again")));
            }
            let name = name.unwrap_or(&old_name);
            if name != old_name && c.query_row("SELECT 1 FROM flows WHERE project_id = ? AND name = ?", [project, name], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                return Err(Error::Conflict(format!("the project has a flow named {name}")));
            }
            if let Some(new_steps) = &new_steps {
                let others: Vec<String> = c.query("SELECT steps FROM flows WHERE project_id = ? AND id != ?", [project, id], |r| r.get(0))?;
                checkpoints_fit(&others, new_steps)?;
            }
            c.execute(
                "UPDATE flows SET name = ?, steps = COALESCE(?, steps), changed_by = ?, changed_at = ?, version = ? WHERE project_id = ? AND id = ?",
                params![name, steps, by, now, at + 1, project, id],
            )?;
            c.execute("INSERT INTO flow_log (project_id, flow_id, name, what, by, at, version) VALUES (?, ?, ?, 'changed', ?, ?, ?)", params![project, id, name, by, now, at + 1])?;
            // New steps are another flow to time: how often the old ones were flaky says nothing.
            if steps.is_some() {
                let last: Option<String> = c.query_row("SELECT last_run FROM flows WHERE project_id = ? AND id = ?", [project, id], |r| r.get(0)).optional()?.flatten();
                if let Some(mut run) = last.and_then(|l| serde_json::from_str::<crate::flows::LastRun>(&l).ok()) {
                    (run.recent, run.recent_changes, run.engine_recent) = (Vec::new(), Vec::new(), Vec::new());
                    run.version = at + 1;
                    c.execute("UPDATE flows SET last_run = ? WHERE project_id = ? AND id = ?", params![json_of(&run)?, project, id])?;
                }
            }
            Ok(())
        })?;
        self.flow(project, id)?.ok_or_else(|| Error::NotFound("no such flow".into()))
    }

    pub fn delete_flow(&self, project: &str, id: &str, by: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let Some((name, version)) = c.query_row("SELECT name, version FROM flows WHERE project_id = ? AND id = ?", [project, id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional()? else {
                return Err(Error::NotFound("no such flow".into()));
            };
            c.execute("DELETE FROM flows WHERE project_id = ? AND id = ?", [project, id])?;
            c.execute("DELETE FROM flow_coverage WHERE project_id = ? AND flow = ?", [project, &name])?;
            c.execute("DELETE FROM flow_recordings WHERE project_id = ? AND flow_id = ?", [project, id])?;
            c.execute("INSERT INTO flow_log (project_id, flow_id, name, what, by, at, version) VALUES (?, ?, ?, 'deleted', ?, ?, ?)", params![project, id, name, by, now, version])?;
            Ok(())
        })
    }

    /// The latest makes, changes and deletes of `project`'s flows, newest first.
    pub fn flow_log(&self, project: &str) -> Result<Vec<crate::flows::FlowLog>> {
        Ok(self.db.read(|c| {
            c.query("SELECT flow_id, name, what, by, at, version FROM flow_log WHERE project_id = ? ORDER BY at DESC, version DESC LIMIT 50", [project], |r| {
                Ok(crate::flows::FlowLog { flow: r.get(0)?, name: r.get(1)?, what: r.get(2)?, by: r.get(3)?, at: r.get(4)?, version: r.get(5)? })
            })
        })?)
    }

    /// A flow's latest run, by its name (one deleted meanwhile records nothing), its outcome in
    /// each engine added to the last [`crate::flows::RECENT_RUNS`] its runs there before kept on
    /// main's previews (`main`: `recent`) or on the others (`recent_changes`), of the flow's
    /// version: how often it's flaky, engine by engine. A run of another version's steps
    /// (`run.version`: one that ended after an edit) records nothing: its outcome says nothing of
    /// the steps the flow has now.
    ///
    /// The run before goes with its recording, and `recording` (a failed run's, cleaned:
    /// [`crate::recording::flow_run`]) is kept beside this one, sealed and bound to the project,
    /// the flow and this run, within the project's sessions' bytes ([`hold_session_bytes`]); none
    /// without the deployment key.
    pub fn set_flow_run(&self, project: &str, name: &str, run: &crate::flows::LastRun, main: bool, recording: Option<&str>) -> Result<()> {
        use crate::flows::{EngineRecent, FlowState, RECENT_RUNS};
        // Sealed before the write, for the flow it names now (one renamed meanwhile keeps none).
        let id: Option<String> = self.db.read(|c| c.query_row("SELECT id FROM flows WHERE project_id = ? AND name = ?", [project, name], |r| r.get(0)).optional())?;
        let sealed = match (recording, self.sealer.get(), &id) {
            (Some(json), Some(sealer), Some(id)) => Some((id.clone(), json.len(), sealer.seal(&flow_recording_aad(project, id, run.at), &crate::recording::pack(json)))),
            _ => None,
        };
        self.db.write(|c| {
            let Some((flow, before, version)) = c.query_row("SELECT id, last_run, version FROM flows WHERE project_id = ? AND name = ?", params![project, name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?))).optional()? else {
                return Ok(());
            };
            if run.version != 0 && run.version != version {
                return Ok(());
            }
            // The run before goes, and its recording with it.
            c.execute("DELETE FROM flow_recordings WHERE project_id = ? AND flow_id = ?", [project, &flow])?;
            if let Some((of, size, sealed)) = sealed.as_ref().filter(|(of, ..)| *of == flow) {
                c.execute(
                    "INSERT INTO flow_recordings (project_id, flow_id, preview_id, run_at, size, stored, sealed) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![project, of, run.preview, run.at, *size as i64, sealed.len() as i64, sealed],
                )?;
                hold_session_bytes(c, project)?;
            }
            let mut run = run.clone();
            run.recording = false;
            // Kept before versions were (0), or of this version: the history goes on.
            let before = before.and_then(|b| serde_json::from_str::<crate::flows::LastRun>(&b).ok()).filter(|b| b.version == 0 || b.version == version);
            (run.recent, run.recent_changes, run.engine_recent) = before.map(|b| (b.recent, b.recent_changes, b.engine_recent)).unwrap_or_default();
            run.version = version;
            let push = |recent: &mut Vec<FlowState>, outcome: FlowState| {
                recent.push(outcome);
                let over = recent.len().saturating_sub(RECENT_RUNS);
                recent.drain(..over);
            };
            let outcome = run.outcome();
            push(if main { &mut run.recent } else { &mut run.recent_changes }, outcome);
            for e in run.engines.iter().map(|e| e.engine.clone()).collect::<Vec<_>>() {
                let outcome = run.outcome_in(Some(&e));
                let at = match run.engine_recent.iter().position(|x| x.engine == e) {
                    Some(i) => i,
                    None => {
                        run.engine_recent.push(EngineRecent { engine: e.clone(), ..Default::default() });
                        run.engine_recent.len() - 1
                    }
                };
                let h = &mut run.engine_recent[at];
                push(if main { &mut h.recent } else { &mut h.recent_changes }, outcome);
            }
            let json = json_of(&run)?;
            Ok::<_, Error>(c.execute("UPDATE flows SET last_run = ? WHERE project_id = ? AND name = ?", params![json, project, name]).map(drop)?)
        })
    }

    /// What flow `flow`'s page ran on main's preview with service `service` at `revision`, of its
    /// steps as replayed (`steps`, a digest): kept in place of what it ran there before, then only
    /// the flow's newest [`crate::coverage::HEADS_KEPT`] revisions, and the project's newest within
    /// [`crate::coverage::PROJECT_BYTES`] (one past it alone is not kept).
    pub fn keep_flow_coverage(&self, project: &str, flow: &str, service: &str, revision: &str, steps: &str, covered: &crate::coverage::Covered) -> Result<()> {
        use crate::coverage::{HEADS_KEPT, PROJECT_BYTES};
        let json = json_of(covered)?;
        if json.len() > PROJECT_BYTES {
            return Ok(());
        }
        let now = self.now_ms()?;
        self.db.write(|c| {
            // Later than any of the project's, whatever the clock: the order they're dropped in.
            let last: i64 = c.query_row("SELECT COALESCE(MAX(at), 0) FROM flow_coverage WHERE project_id = ?", [project], |r| r.get(0))?;
            let at = now.max(last + 1);
            c.execute(
                "INSERT INTO flow_coverage (project_id, flow, revision, service, steps, json, bytes, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (project_id, flow, revision) DO UPDATE SET service = excluded.service, steps = excluded.steps, json = excluded.json, bytes = excluded.bytes, at = excluded.at",
                params![project, flow, revision, service, steps, json, json.len() as i64, at],
            )?;
            let old: Vec<String> = c.query("SELECT revision FROM flow_coverage WHERE project_id = ? AND flow = ? ORDER BY at DESC, revision DESC", [project, flow], |r| r.get(0))?;
            for rev in old.iter().skip(HEADS_KEPT) {
                c.execute("DELETE FROM flow_coverage WHERE project_id = ? AND flow = ? AND revision = ?", [project, flow, rev])?;
            }
            let rows: Vec<(String, String, i64)> = c.query("SELECT flow, revision, bytes FROM flow_coverage WHERE project_id = ? ORDER BY at DESC, flow, revision", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut total = 0;
            for (f, rev, bytes) in rows {
                total += bytes;
                if total > PROJECT_BYTES as i64 {
                    c.execute("DELETE FROM flow_coverage WHERE project_id = ? AND flow = ? AND revision = ?", [project, &f, &rev])?;
                }
            }
            Ok::<_, Error>(())
        })
    }

    /// What every flow on `service` ran on main's preview at `revision`: `(flow, steps, covered)`.
    pub fn flow_coverage(&self, project: &str, service: &str, revision: &str) -> Result<Vec<(String, String, crate::coverage::Covered)>> {
        let rows: Vec<(String, String, String)> = self.db.read(|c| c.query("SELECT flow, steps, json FROM flow_coverage WHERE project_id = ? AND service = ? AND revision = ? ORDER BY flow", [project, service, revision], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        Ok(rows.into_iter().filter_map(|(f, s, j)| Some((f, s, serde_json::from_str(&j).ok()?))).collect())
    }

    // ── deploy hooks: a secret URL that rebuilds a project's previews of some branches ──

    /// A new hook for `project`'s previews of `branches` (globs): its secret, returned once and
    /// kept only as its SHA-256 (`rlb_…`, a roll secret leak scanning finds).
    pub fn create_hook(&self, project: &str, name: &str, branches: &[String], by: &str, maker: Option<&str>) -> Result<(Hook, String)> {
        let secret = roll_auth::credentials::new_secret("rlb_");
        let (id, hash, now) = (format!("hk_{}", crate::new_id()), bypass_hash(&secret), self.now_ms()?);
        let globs = serde_json::to_string(branches).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM hooks WHERE project_id = ?", [project], |r| r.get(0))?;
            if n >= MAX_HOOKS {
                return Err(Error::Conflict(format!("the project has {MAX_HOOKS} deploy hooks: delete one first")));
            }
            c.execute("INSERT INTO hooks (id, project_id, name, branches, hash, created_at, created_by, maker) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", params![id, project, name, globs, hash, now, by, maker])?;
            Ok(())
        })?;
        Ok((Hook { id, project: project.to_string(), name: name.to_string(), branches: branches.to_vec(), created_at: now, fired_at: None, made_by: by.to_string(), maker: maker.map(str::to_string) }, secret))
    }

    /// `project`'s hooks (never their secrets).
    pub fn hooks(&self, project: &str) -> Result<Vec<Hook>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {HOOK_COLUMNS} FROM hooks WHERE project_id = ? ORDER BY created_at, id"), [project], hook_row))?)
    }

    pub fn delete_hook(&self, project: &str, id: &str) -> Result<()> {
        let n = self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM hooks WHERE project_id = ? AND id = ?", [project, id])?))?;
        if n == 0 {
            return Err(Error::NotFound("no such deploy hook".into()));
        }
        Ok(())
    }

    /// The hook a secret is, if it's a live one.
    pub fn hook_by_secret(&self, secret: &str) -> Result<Option<Hook>> {
        let hash = bypass_hash(secret);
        Ok(self.db.read(|c| c.query_row(&format!("SELECT {HOOK_COLUMNS} FROM hooks WHERE hash = ?"), [hash.as_str()], hook_row).optional())?)
    }

    /// Records a firing at `now` unless the hook fired less than `every` ms ago: whether it
    /// counts (a CMS that saves often makes one rebuild a minute, not one a save).
    pub fn fire_hook(&self, id: &str, now: i64, every: i64) -> Result<bool> {
        Ok(self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE hooks SET fired_at = ?1 WHERE id = ?2 AND (fired_at IS NULL OR fired_at <= ?3)", params![now, id, now - every])?))? > 0)
    }

    /// One more rebuild asked of a preview (a deploy hook): its services are built again at their
    /// heads, with nothing cached.
    pub fn add_rebuild(&self, id: &str) -> Result<()> {
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE previews SET rebuilds = rebuilds + 1, next_at = 0, generation = generation + 1 WHERE id = ?", [id])?))?;
        Ok(())
    }

    /// How many rebuilds were asked of a preview.
    pub fn rebuilds(&self, id: &str) -> Result<i64> {
        Ok(self.db.read(|c| c.query_row("SELECT rebuilds FROM previews WHERE id = ?", [id], |r| r.get(0)).optional())?.unwrap_or(0))
    }

    /// A Git URL service's branch whose pull request's opener the project skips (`skip_authors`):
    /// its pushes make no preview until the pull request closes, the branch goes or a title asks.
    pub fn set_git_skip(&self, project: &str, repo: &str, branch: &str, on: bool) -> Result<()> {
        self.db.write(|c| {
            if on {
                c.execute("INSERT INTO git_skips (project_id, repo, branch) VALUES (?, ?, ?) ON CONFLICT DO NOTHING", [project, repo, branch])?;
            } else {
                c.execute("DELETE FROM git_skips WHERE project_id = ? AND repo = ? AND branch = ?", [project, repo, branch])?;
            }
            Ok::<_, Error>(())
        })
    }

    pub fn git_skipped(&self, project: &str, repo: &str, branch: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT 1 FROM git_skips WHERE project_id = ? AND repo = ? AND branch = ?", [project, repo, branch], |_| Ok(())).optional())?.is_some())
    }

    /// When `project`'s bypass secret was made and by whom, if it has one.
    pub fn bypass_made(&self, project: &str) -> Result<Option<BypassMade>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT created_at, created_by FROM bypass WHERE project_id = ?", [project], |r| {
                Ok(BypassMade { created_at: r.get(0)?, made_by: r.get::<_, Option<String>>(1)?.unwrap_or_else(|| OPERATOR.into()) })
            })
            .optional()
        })?)
    }

    /// `project`'s bypass secret's maker was just asked about (and still may).
    pub fn bypass_maker_checked(&self, project: &str, now: i64) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE bypass SET maker_checked = ? WHERE project_id = ?", params![now, project]).map(drop))?;
        Ok(())
    }

    /// The bypass secrets a person made whose maker was last asked about at `before` or
    /// earlier: `(project, maker, when asked)`.
    pub fn bypass_makers_due(&self, before: i64) -> Result<Vec<(String, String, i64)>> {
        Ok(self.db.read(|c| c.query("SELECT project_id, maker, maker_checked FROM bypass WHERE maker IS NOT NULL AND maker_checked <= ? ORDER BY project_id", [before], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?)
    }

    /// Deletes `project`'s bypass secret if it's still `maker`'s (they may no longer: one
    /// someone else rotated in since stays). Who made it, by their handle, when it went.
    pub fn end_bypass(&self, project: &str, maker: &str) -> Result<Option<String>> {
        self.db.write(|c| {
            let by: Option<Option<String>> = c.query_row("SELECT created_by FROM bypass WHERE project_id = ? AND maker = ?", params![project, maker], |r| r.get(0)).optional()?;
            let Some(by) = by else { return Ok::<_, Error>(None) };
            c.execute("DELETE FROM bypass WHERE project_id = ? AND maker = ?", params![project, maker])?;
            Ok(Some(by.unwrap_or_else(|| OPERATOR.into())))
        })
    }

    /// Notes `asked` as preview `id`'s replay, unless one asked after `since` is still running
    /// (no outcome yet), whatever its head: that one, and nothing is written. One write, so two
    /// asks at once (on two nodes too) are one replay.
    pub fn start_replay(&self, id: &str, asked: &crate::Replay, since: i64) -> Result<Option<crate::Replay>> {
        let json = serde_json::to_string(asked).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            let was: Option<String> = c.query_row("SELECT json FROM runtime_facts WHERE preview_id = ? AND kind = 'replay'", [id], |r| r.get(0)).optional()?;
            let going = was.and_then(|j| serde_json::from_str::<crate::Replay>(&j).ok()).filter(|x| x.ok.is_none() && x.at > since);
            if going.is_some() {
                return Ok::<_, Error>(going);
            }
            c.execute("INSERT INTO runtime_facts (preview_id, kind, json) VALUES (?1, 'replay', ?2) ON CONFLICT (preview_id, kind) DO UPDATE SET json = excluded.json", params![id, json])?;
            Ok(None)
        })
    }

    /// What a build `project`'s previews share is keyed by beyond its service and revision
    /// (docs/previews.md, "Builds shared across previews"): its repo, its folder, whose code
    /// built it (the repo's own, the only code that shares) and the variables it's given, by
    /// name and value, as 40 hex digits of an HMAC under the deployment's signing key. Keyed, so
    /// the names it's kept under (an image's, an object's) and the logs it's in say nothing of a
    /// value, not even to someone who guesses one; the same on every node, and, like the
    /// preview's own keys, new with a new signing key (the next start builds again). Each field
    /// goes in with its length, so no two inputs read the same.
    pub fn shared_build_key(&self, project: &str, repo: &str, service: &str, dir: Option<&str>, env: &[(String, String)]) -> Result<String> {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.signing_key()?).map_err(|e| Error::Internal(e.to_string()))?;
        let mut field = |v: &[u8]| {
            m.update(&(v.len() as u64).to_be_bytes());
            m.update(v);
        };
        field(b"shared-build:repo");
        for v in [project, repo, service, dir.unwrap_or("")] {
            field(v.as_bytes());
        }
        // By name, whatever order they were set in.
        let mut vars: Vec<&(String, String)> = env.iter().collect();
        vars.sort();
        for (k, v) in vars {
            field(k.as_bytes());
            field(v.as_bytes());
        }
        Ok(hex::encode(&m.finalize().into_bytes()[..20]))
    }

    /// Whether a preview of `project` running the repo's own code (trusted: the only ones a
    /// shared build is ever started from) runs `revision` of `service`, or keeps it as an
    /// earlier push: what a build the project's previews share stays for. `beside`: a preview
    /// that doesn't count (its service is going).
    pub fn project_runs(&self, project: &str, service: &str, revision: &str, beside: Option<&str>) -> Result<bool> {
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT 1 FROM previews p WHERE p.project_id = ? AND p.id <> ? AND p.trusted <> 0 AND (EXISTS (SELECT 1 FROM services s WHERE s.preview_id = p.id AND s.name = ? AND s.revision = ?) \
                 OR EXISTS (SELECT 1 FROM pinned n WHERE n.preview_id = p.id AND n.service = ? AND n.revision = ?)) LIMIT 1",
                [project, beside.unwrap_or(""), service, revision, service, revision],
                |_| Ok(()),
            )
            .optional()
        })?
        .is_some())
    }

    /// Whether any preview but `except` has a service from `repo`.
    /// The project a repo's package cache counts to: that of a preview with a service of the
    /// repo (the first by id when previews of several projects have one). None: no preview has
    /// a service of it.
    pub fn repo_project(&self, repo: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT p.project_id FROM services s JOIN previews p ON p.id = s.preview_id WHERE s.repo = ? ORDER BY p.project_id LIMIT 1", [repo], |r| r.get(0)).optional())?)
    }

    pub fn repo_has_other_services(&self, repo: &str, except: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT 1 FROM services WHERE repo = ? AND preview_id <> ? LIMIT 1", [repo, except], |_| Ok(())).optional())?.is_some())
    }

    /// The preview and service a host label serves.
    /// The preview and service a host label is; an earlier push's host is `<service>@<revision>`.
    /// The project's own preview domain as last read from roll apps (`(base, https)`).
    pub fn project_domain(&self, project: &str) -> Result<Option<(String, bool)>> {
        Ok(self.db.read(|c| c.query_row("SELECT base, https FROM project_domains WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))).optional())?)
    }

    /// Keeps `project`'s own preview domain: whether it changed. Its runtime services' URLs move
    /// with it (`url`: a host label's URL under the domain now in force; `old_url`: under the one
    /// before); a URL roll apps chose isn't previews' to move (apps says its own at each deploy).
    pub fn set_project_domain(&self, project: &str, domain: Option<(&str, bool)>, url: &dyn Fn(&str) -> String, old_url: &dyn Fn(&str) -> String) -> Result<bool> {
        if self.project_domain(project)?.as_ref().map(|(b, h)| (b.as_str(), *h)) == domain {
            return Ok(false);
        }
        self.db.write(|c| {
            match domain {
                // roll apps verified one owner of a base: another project's row for it is stale.
                Some((base, https)) => {
                    c.execute("DELETE FROM project_domains WHERE base = ? AND project_id <> ?", [base, project])?;
                    c.execute(
                        "INSERT INTO project_domains (project_id, base, https) VALUES (?, ?, ?) ON CONFLICT (project_id) DO UPDATE SET base = excluded.base, https = excluded.https",
                        params![project, base, https as i64],
                    )?;
                }
                None => {
                    c.execute("DELETE FROM project_domains WHERE project_id = ?", [project])?;
                }
            }
            let hosts: Vec<(String, String, String, String)> = c.query(
                "SELECT s.preview_id, s.name, s.host, s.url FROM services s JOIN previews p ON p.id = s.preview_id WHERE p.project_id = ?",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            for (preview, name, host, was) in hosts {
                if was == old_url(&host) {
                    c.execute("UPDATE services SET url = ? WHERE preview_id = ? AND name = ?", params![url(&host), preview, name])?;
                }
            }
            Ok::<_, Error>(())
        })?;
        Ok(true)
    }

    /// Every project's own preview domain's base.
    pub fn domain_bases(&self) -> Result<Vec<String>> {
        Ok(self.db.read(|c| c.query("SELECT base FROM project_domains", (), |r| r.get(0)))?)
    }

    /// The preview and service `<label>.<base>` names under a project's own preview domain: only
    /// a preview of the project that holds the domain.
    pub fn service_for_domain_host(&self, label: &str, base: &str) -> Result<Option<(String, String)>> {
        let Some(project) = self.db.read(|c| c.query_row("SELECT project_id FROM project_domains WHERE base = ?", [base], |r| r.get::<_, String>(0)).optional())? else { return Ok(None) };
        let Some((preview, service)) = self.service_for_host(label)? else { return Ok(None) };
        let theirs = self.db.read(|c| c.query_row("SELECT project_id FROM previews WHERE id = ?", [preview.as_str()], |r| r.get::<_, String>(0)).optional())?;
        Ok((theirs.as_deref() == Some(project.as_str())).then_some((preview, service)))
    }

    pub fn service_for_host(&self, host: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.read(|c| {
            // Never a worker's: its host names its container, and nothing is served from it.
            if let Some(found) = c.query_row("SELECT preview_id, name FROM services WHERE host = ? AND worker = 0", [host], |r| Ok((r.get(0)?, r.get(1)?))).optional()? {
                return Ok(Some(found));
            }
            c.query_row("SELECT preview_id, service, revision FROM pinned WHERE host = ?", [host], |r| {
                Ok((r.get::<_, String>(0)?, format!("{}@{}", r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            })
            .optional()
        })?)
    }

    /// An earlier push no longer kept, by the host it had (a label).
    pub fn gone_push(&self, host: &str) -> Result<Option<GonePush>> {
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT g.preview_id, g.service, g.revision, s.url FROM gone_pushes g LEFT JOIN services s ON s.preview_id = g.preview_id AND s.name = g.service WHERE g.host = ?",
                [host],
                |r| Ok(GonePush { preview: r.get(0)?, service: r.get(1)?, revision: r.get(2)?, current_url: r.get(3)? }),
            )
            .optional()
        })?)
    }

    /// A preview's earlier pushes it no longer keeps (the latest [`GONE_KEPT`]), newest first:
    /// each one's host (`apps:…` for a roll apps build), service, revision and when it went.
    pub fn gone_pushes(&self, id: &str) -> Result<Vec<(String, String, String, i64)>> {
        Ok(self.db.read(|c| c.query("SELECT host, service, revision, at FROM gone_pushes WHERE preview_id = ? ORDER BY at DESC, host", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?)
    }

    /// [`Store::gone_push`] under a project's own preview domain (`base`): only that project's.
    pub fn gone_domain_push(&self, label: &str, base: &str) -> Result<Option<GonePush>> {
        let Some(project) = self.db.read(|c| c.query_row("SELECT project_id FROM project_domains WHERE base = ?", [base], |r| r.get::<_, String>(0)).optional())? else { return Ok(None) };
        let Some(g) = self.gone_push(label)? else { return Ok(None) };
        let theirs = self.db.read(|c| c.query_row("SELECT project_id FROM previews WHERE id = ?", [g.preview.as_str()], |r| r.get::<_, String>(0)).optional())?;
        Ok((theirs.as_deref() == Some(project.as_str())).then_some(g))
    }

    /// The host a service (or an earlier push's, `<service>@<revision>`) answers on.
    pub fn service_host(&self, id: &str, name: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| match name.split_once('@') {
            // Main's code on the preview's data (`web@main`), and the service on a copy of it for
            // a change's replayed writes (`web@replay-<change's preview>`): a host of its own no
            // visitor reaches.
            Some((svc, tag)) if crate::on_a_copy(tag) => c.query_row("SELECT host FROM services WHERE preview_id = ? AND name = ?", [id, svc], |r| r.get::<_, String>(0)).optional().map(|h| h.map(|h| format!("{}-{tag}", crate::label_part(&h, 62 - tag.len())))),
            Some((svc, rev)) => c.query_row("SELECT host FROM pinned WHERE preview_id = ? AND service = ? AND revision = ?", [id, svc, rev], |r| r.get(0)).optional(),
            None => c.query_row("SELECT host FROM services WHERE preview_id = ? AND name = ?", [id, name], |r| r.get(0)).optional(),
        })?)
    }

    /// The data kept for earlier pushes: a snapshot of a branch per head ([`PinnedData`]).
    pub fn pinned_data(&self, id: &str) -> Result<Vec<PinnedData>> {
        let rows = self.db.read(|c| {
            c.query("SELECT revision, kind, parent, name, ref, kept, source FROM pinned_data WHERE preview_id = ? ORDER BY at", [id], |r| {
                let kind: String = r.get(1)?;
                Ok(PinnedData { revision: r.get(0)?, kind: Kind::parse(&kind).unwrap_or(Kind::Postgres), parent: r.get(2)?, name: r.get(3)?, r#ref: r.get(4)?, kept: r.get(5)?, source: r.get(6)? })
            })
        })?;
        rows.into_iter()
            .map(|mut d| {
                d.kept = self.open_kept(&kept_aad(id, d.kind, &d.parent, &d.revision), d.kept.take())?;
                Ok(d)
            })
            .collect()
    }

    pub fn add_pinned_data(&self, id: &str, d: &PinnedData) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO pinned_data (preview_id, revision, kind, parent, name, ref, kept, at, source) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, revision, kind, parent) DO UPDATE SET name = excluded.name, ref = excluded.ref, kept = excluded.kept, source = excluded.source",
                params![id, d.revision, d.kind.as_str(), d.parent, d.name, d.r#ref, self.seal_kept(&kept_aad(id, d.kind, &d.parent, &d.revision), &d.kept), now, d.source],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// What an earlier push's copy holds and costs, as its product last said.
    pub fn set_pinned_usage(&self, id: &str, d: &PinnedData, u: &crate::ports::Usage) -> Result<()> {
        self.db.write(|c| {
            c.execute(
                "UPDATE pinned_data SET bytes = ?, usd_month = ?, spent_usd = ? WHERE preview_id = ? AND revision = ? AND kind = ? AND parent = ?",
                params![u.bytes, u.storage_usd_month, u.month_to_date_usd, id, d.revision, d.kind.as_str(), d.parent],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// The earlier pushes' copies' `(bytes, usd a month kept, billed this month)`.
    pub fn pinned_usage(&self, id: &str) -> Result<Vec<(i64, f64, f64)>> {
        Ok(self.db.read(|c| c.query("SELECT bytes, usd_month, spent_usd FROM pinned_data WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?)
    }

    pub fn drop_pinned_data(&self, id: &str, d: &PinnedData) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM pinned_data WHERE preview_id = ? AND revision = ? AND kind = ? AND parent = ?", params![id, d.revision, d.kind.as_str(), d.parent])?;
            Ok::<_, Error>(())
        })
    }

    /// A preview's restore points, oldest first.
    pub fn restore_points(&self, id: &str) -> Result<Vec<RestorePoint>> {
        let mut out: Vec<RestorePoint> = Vec::new();
        for (point, label, by, at, kind, parent) in self.db.read(|c| {
            c.query("SELECT point, label, by, at, kind, parent FROM restore_points WHERE preview_id = ? ORDER BY at, point, kind, parent", [id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?))
            })
        })? {
            let data = format!("{kind}:{parent}");
            match out.last_mut() {
                Some(p) if p.id == point => p.data.push(data),
                _ => out.push(RestorePoint { id: point, label, by, at, data: vec![data] }),
            }
        }
        Ok(out)
    }

    /// The branches restore points hold: `point`'s, or every one's.
    pub fn point_data(&self, id: &str, point: Option<&str>) -> Result<Vec<PointData>> {
        let rows = self.db.read(|c| {
            c.query(
                "SELECT point, kind, parent, name, ref, kept, source, mask FROM restore_points WHERE preview_id = ? AND (CAST(? AS TEXT) IS NULL OR point = ?) ORDER BY at",
                params![id, point, point],
                |r| {
                    let kind: String = r.get(1)?;
                    Ok(PointData { point: r.get(0)?, kind: Kind::parse(&kind).unwrap_or(Kind::Postgres), parent: r.get(2)?, name: r.get(3)?, r#ref: r.get(4)?, kept: r.get(5)?, source: r.get(6)?, mask: r.get(7)? })
                },
            )
        })?;
        rows.into_iter()
            .map(|mut d| {
                d.kept = self.open_kept(&kept_aad(id, d.kind, &d.parent, &d.point), d.kept.take())?;
                Ok(d)
            })
            .collect()
    }

    pub fn add_point_data(&self, id: &str, label: &str, by: &str, at: i64, d: &PointData) -> Result<()> {
        self.db.write(|c| {
            c.execute(
                "INSERT INTO restore_points (preview_id, point, label, by, at, kind, parent, name, ref, kept, source, mask) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, point, kind, parent) DO UPDATE SET name = excluded.name, ref = excluded.ref, kept = excluded.kept",
                params![id, d.point, label, by, at, d.kind.as_str(), d.parent, d.name, d.r#ref, self.seal_kept(&kept_aad(id, d.kind, &d.parent, &d.point), &d.kept), d.source, d.mask],
            )?;
            Ok::<_, Error>(())
        })
    }

    pub fn drop_point_data(&self, id: &str, d: &PointData) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM restore_points WHERE preview_id = ? AND point = ? AND kind = ? AND parent = ?", params![id, d.point, d.kind.as_str(), d.parent])?;
            Ok::<_, Error>(())
        })
    }

    /// Keep `revision` of `service` reachable at a host of its own (an earlier push), and the
    /// [`PINNED_KEEP`] latest per service. Returns the ones that no longer fit, by
    /// `<service>@<revision>`, whose containers go.
    pub fn pin(&self, id: &str, service: &str, revision: &str, url: &dyn Fn(&str) -> String) -> Result<Vec<String>> {
        self.pin_at(id, service, revision, None, url)
    }

    /// The earlier pushes of `revision` kept at their backend's own URL ([`Store::pin_build`]).
    pub fn unpin_builds(&self, id: &str, revision: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM pinned WHERE preview_id = ? AND revision = ? AND host LIKE 'apps:%'", params![id, revision])?;
            Ok::<_, Error>(())
        })
    }

    /// [`Store::pin`] for a build its backend keeps at a URL of its own (roll apps' deployment
    /// URL): nothing of roll previews' answers for it. Its host is kept as `apps:<host>`, which no
    /// DNS label can be, so roll previews' proxy never takes a request as its.
    pub fn pin_build(&self, id: &str, service: &str, revision: &str, own_url: &str) -> Result<Vec<String>> {
        self.pin_at(id, service, revision, Some(own_url), &|_| String::new())
    }

    fn pin_at(&self, id: &str, service: &str, revision: &str, own_url: Option<&str>, url: &dyn Fn(&str) -> String) -> Result<Vec<String>> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let (host, url) = match own_url {
                Some(u) => (format!("apps:{}", u.split("://").last().unwrap_or(u).split('/').next().unwrap_or(u)), u.to_string()),
                None => {
                    let slug: String = c.query_row("SELECT slug FROM previews WHERE id = ?", [id], |r| r.get(0))?;
                    let short: String = revision.strip_prefix("cs_").unwrap_or(revision).chars().take(10).collect();
                    let mut host = crate::label_part(&format!("{service}-{short}-{slug}"), 63);
                    if host_taken(c, &host)? {
                        host = format!("{}-{}", crate::label_part(&host, 58), &id[id.len() - 4..]);
                    }
                    let u = url(&host);
                    (host, u)
                }
            };
            // Strictly after the service's newest push, so the oldest is always the one that goes
            // (pushes within one millisecond would otherwise tie, and either could go).
            let newest: i64 = c.query_row("SELECT COALESCE(MAX(at), 0) FROM pinned WHERE preview_id = ? AND service = ?", params![id, service], |r| r.get(0))?;
            let at = now.max(newest + 1);
            c.execute(
                "INSERT INTO pinned (preview_id, service, revision, host, url, at) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (preview_id, service, revision) DO UPDATE SET at = excluded.at",
                params![id, service, revision, host, url, at],
            )?;
            // Kept again (started on demand): its link isn't a gone push's any more.
            c.execute("DELETE FROM gone_pushes WHERE host = ?", [host.as_str()])?;
            let old: Vec<String> = c.query(
                "SELECT revision FROM pinned WHERE preview_id = ? AND service = ? ORDER BY at DESC LIMIT 1000 OFFSET ?",
                params![id, service, PINNED_KEEP as i64],
                |r| r.get(0),
            )?;
            for rev in &old {
                // Its host says it's gone (and where the current one is), not that nothing's there.
                c.execute(
                    "INSERT INTO gone_pushes (host, preview_id, service, revision, at) SELECT host, preview_id, service, revision, ? FROM pinned WHERE preview_id = ? AND service = ? AND revision = ? \
                     ON CONFLICT (host) DO UPDATE SET preview_id = excluded.preview_id, service = excluded.service, revision = excluded.revision, at = excluded.at",
                    params![now, id, service, rev],
                )?;
                c.execute("DELETE FROM pinned WHERE preview_id = ? AND service = ? AND revision = ?", params![id, service, rev])?;
            }
            // The latest few a preview's gone pushes say so; older ones are just gone.
            c.execute(
                "DELETE FROM gone_pushes WHERE preview_id = ? AND host NOT IN (SELECT host FROM gone_pushes WHERE preview_id = ? ORDER BY at DESC LIMIT ?)",
                params![id, id, GONE_KEPT as i64],
            )?;
            Ok::<_, Error>(old.into_iter().map(|rev| format!("{service}@{rev}")).collect())
        })
    }

    // ── note crops: a picture of each note's element, cropped by a screenshot run ──

    /// Keep a note's crop (a PNG of at most [`CROP_MAX`] bytes; a bigger one is dropped), at
    /// most [`CROPS_KEPT`] a preview (the oldest go). Never over the reviewer's own picture.
    pub fn set_note_crop(&self, id: &str, note: &str, png: &[u8], seen: Option<&str>) -> Result<()> {
        if png.len() > CROP_MAX || !png.starts_with(b"\x89PNG") {
            return Ok(());
        }
        self.put_note_picture(id, note, png, None, seen, None)
    }

    /// Keep the picture a note's reviewer took of their own tab ([`crate::notes::screen_ok`]
    /// checked it) as the note's, over roll's crop: `own` is `team` or `guest`.
    pub fn set_own_crop(&self, id: &str, note: &str, image: &[u8], mime: &str, own: &str) -> Result<()> {
        self.put_note_picture(id, note, image, Some(mime), None, Some(own))
    }

    fn put_note_picture(&self, id: &str, note: &str, image: &[u8], mime: Option<&str>, seen: Option<&str>, own: Option<&str>) -> Result<()> {
        use base64::Engine as _;
        let now = self.now_ms()?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(image);
        self.db.write(|c| {
            c.execute(
                "INSERT INTO note_crops (preview_id, note_id, png, at, seen, mime, own) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (preview_id, note_id) DO UPDATE SET png = excluded.png, at = excluded.at, seen = excluded.seen, mime = excluded.mime, own = excluded.own WHERE note_crops.own IS NULL OR excluded.own IS NOT NULL",
                params![id, note, b64, now, seen, mime, own],
            )?;
            c.execute(
                "DELETE FROM note_crops WHERE preview_id = ? AND note_id NOT IN (SELECT note_id FROM note_crops WHERE preview_id = ? ORDER BY at DESC, note_id LIMIT ?)",
                params![id, id, CROPS_KEPT as i64],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// The notes of `id` that have a picture: how roll's crop was taken when as its reviewer saw
    /// it, and whose it is when its reviewer took it.
    pub fn cropped_notes(&self, id: &str) -> Result<std::collections::HashMap<String, Cropped>> {
        Ok(self.db.read(|c| c.query("SELECT note_id, seen, own FROM note_crops WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))))?.into_iter().collect())
    }

    /// A note's picture.
    pub fn note_crop(&self, id: &str, note: &str) -> Result<Option<Crop>> {
        use base64::Engine as _;
        type Row = (String, Option<String>, Option<String>, Option<String>);
        let row: Option<Row> = self.db.read(|c| c.query_row("SELECT png, seen, mime, own FROM note_crops WHERE preview_id = ? AND note_id = ?", [id, note], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?;
        Ok(row.and_then(|(b64, seen, mime, own)| base64::engine::general_purpose::STANDARD.decode(b64).ok().map(|image| Crop { image, mime: mime.unwrap_or_else(|| "image/png".into()), seen, own })))
    }

    // ── own_screens: a reviewer's picture of their own tab, waiting for its note ──

    /// Keep a picture a reviewer took (checked: [`crate::notes::screen_ok`]) until their note
    /// claims it, at most [`SCREEN_WAITS_MS`], at most [`SCREENS_WAITING`] per visitor. Its token.
    pub fn keep_screen(&self, id: &str, owner: &str, visitor: &str, image: &[u8], mime: &str) -> Result<String> {
        use base64::Engine as _;
        let now = self.now_ms()?;
        let token = format!("rsc_{}", new_token());
        let b64 = base64::engine::general_purpose::STANDARD.encode(image);
        self.db.write(|c| {
            c.execute("DELETE FROM own_screens WHERE at <= ?", [now - SCREEN_WAITS_MS])?;
            c.execute("INSERT INTO own_screens (preview_id, token, owner, visitor, image, mime, at) VALUES (?, ?, ?, ?, ?, ?, ?)", params![id, token, owner, visitor, b64, mime, now])?;
            c.execute(
                "DELETE FROM own_screens WHERE preview_id = ? AND visitor = ? AND token NOT IN (SELECT token FROM own_screens WHERE preview_id = ? AND visitor = ? ORDER BY at DESC, token LIMIT ?)",
                params![id, visitor, id, visitor, SCREENS_WAITING as i64],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok(token)
    }

    /// A waiting picture of `owner`'s, taken (once) for its note: `(image, mime)`.
    pub fn take_screen(&self, id: &str, token: &str, owner: &str) -> Result<Option<(Vec<u8>, String)>> {
        use base64::Engine as _;
        let now = self.now_ms()?;
        let row: Option<(String, String)> = self.db.write(|c| {
            let row = c.query_row("SELECT image, mime FROM own_screens WHERE preview_id = ? AND token = ? AND owner = ? AND at > ?", params![id, token, owner, now - SCREEN_WAITS_MS], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            c.execute("DELETE FROM own_screens WHERE preview_id = ? AND token = ? AND owner = ?", params![id, token, owner])?;
            Ok::<_, Error>(row)
        })?;
        Ok(row.and_then(|(b64, mime)| base64::engine::general_purpose::STANDARD.decode(b64).ok().map(|image| (image, mime))))
    }

    // ── note_requests: a reviewer's own requests through roll, waiting for their note, then its ──

    /// Keep a visitor's own request lines (masked already) until their note claims them, as
    /// long as a picture waits ([`SCREEN_WAITS_MS`]), at most [`SCREENS_WAITING`] waiting per
    /// visitor. Their token.
    pub fn keep_requests(&self, id: &str, owner: &str, visitor: &str, lines: &[crate::RequestLine]) -> Result<String> {
        let now = self.now_ms()?;
        let token = format!("rrq_{}", new_token());
        let json = serde_json::to_string(lines).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            c.execute("DELETE FROM note_requests WHERE note_id = '' AND at <= ?", [now - SCREEN_WAITS_MS])?;
            c.execute("INSERT INTO note_requests (preview_id, token, owner, visitor, lines, at) VALUES (?, ?, ?, ?, ?, ?)", params![id, token, owner, visitor, json, now])?;
            c.execute(
                "DELETE FROM note_requests WHERE preview_id = ? AND visitor = ? AND note_id = '' AND token NOT IN (SELECT token FROM note_requests WHERE preview_id = ? AND visitor = ? AND note_id = '' ORDER BY at DESC, token LIMIT ?)",
                params![id, visitor, id, visitor, SCREENS_WAITING as i64],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok(token)
    }

    /// `owner`'s waiting lines become `note`'s: a token once, a note once (its first), the
    /// latest [`NOTE_REQUESTS_KEPT`] notes' kept per preview. Whether they did.
    pub fn claim_requests(&self, id: &str, token: &str, owner: &str, note: &str) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let claimed = c.execute(
                "UPDATE note_requests SET note_id = ?1 WHERE preview_id = ?2 AND token = ?3 AND owner = ?4 AND note_id = '' AND at > ?5 AND NOT EXISTS (SELECT 1 FROM note_requests n WHERE n.preview_id = ?2 AND n.note_id = ?1)",
                params![note, id, token, owner, now - SCREEN_WAITS_MS],
            )? > 0;
            if claimed {
                c.execute(
                    "DELETE FROM note_requests WHERE preview_id = ?1 AND note_id <> '' AND token NOT IN (SELECT token FROM note_requests WHERE preview_id = ?1 AND note_id <> '' ORDER BY at DESC, token LIMIT ?2)",
                    params![id, NOTE_REQUESTS_KEPT as i64],
                )?;
            }
            Ok::<_, Error>(claimed)
        })
    }

    /// Each note's own requests through roll (by the note's id), newest first.
    pub fn note_requests(&self, id: &str) -> Result<std::collections::HashMap<String, Vec<crate::RequestLine>>> {
        let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT note_id, lines FROM note_requests WHERE preview_id = ? AND note_id <> ''", [id], |r| Ok((r.get(0)?, r.get(1)?))))?;
        Ok(rows.into_iter().filter_map(|(note, lines)| serde_json::from_str(&lines).ok().map(|l| (note, l))).collect())
    }

    // ── note_recordings: a note's session replay, waiting for its note, then its ──

    /// Whether recordings are kept here: only sealed, so only with the deployment key.
    pub fn keeps_recordings(&self) -> bool {
        self.sealer.get().is_some()
    }

    /// Whether notes' drafts are kept here ([`Store::keep_draft`]): only sealed, as recordings.
    pub fn keeps_drafts(&self) -> bool {
        self.sealer.get().is_some()
    }

    /// Keep a recording (cleaned: [`crate::recording::clean`]) a visitor's page sent through
    /// `service`, sealed with the deployment key and bound to its preview and row, until their
    /// note claims it: as long as a picture waits ([`SCREEN_WAITS_MS`]), at most
    /// [`crate::recording::WAITING`] waiting per visitor. Its token, or `None` without the key
    /// (nothing is kept in the clear).
    pub fn keep_recording(&self, id: &str, owner: &str, visitor: &str, service: &str, json: &str) -> Result<Option<String>> {
        let Some(sealer) = self.sealer.get() else { return Ok(None) };
        let now = self.now_ms()?;
        let token = format!("rrc_{}", new_token());
        let sealed = sealer.seal(&recording_aad(id, &token), &crate::recording::pack(json));
        self.db.write(|c| {
            let stale: Vec<String> = c.query("SELECT DISTINCT preview_id FROM note_recordings WHERE note_id = '' AND at <= ?", [now - SCREEN_WAITS_MS], |r| r.get(0))?;
            c.execute("DELETE FROM note_recordings WHERE note_id = '' AND at <= ?", [now - SCREEN_WAITS_MS])?;
            c.execute("INSERT INTO note_recordings (preview_id, token, owner, visitor, service, size, sealed, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", params![id, token, owner, visitor, service, json.len() as i64, sealed, now])?;
            c.execute(
                "DELETE FROM note_recordings WHERE preview_id = ? AND visitor = ? AND note_id = '' AND token NOT IN (SELECT token FROM note_recordings WHERE preview_id = ? AND visitor = ? AND note_id = '' ORDER BY at DESC, token LIMIT ?)",
                params![id, visitor, id, visitor, crate::recording::WAITING as i64],
            )?;
            for p in stale.iter().map(String::as_str).chain([id]) {
                prune_replay_assets(c, Pruned::Preview(p))?;
            }
            Ok::<_, Error>(())
        })?;
        Ok(Some(token))
    }

    /// `owner`'s waiting recording becomes `note`'s: a token once, a note once (its first), the
    /// latest [`crate::recording::KEPT`] notes' kept per preview. Whether it did.
    pub fn claim_recording(&self, id: &str, token: &str, owner: &str, note: &str) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let claimed = c.execute(
                "UPDATE note_recordings SET note_id = ?1 WHERE preview_id = ?2 AND token = ?3 AND owner = ?4 AND note_id = '' AND at > ?5 AND NOT EXISTS (SELECT 1 FROM note_recordings n WHERE n.preview_id = ?2 AND n.note_id = ?1)",
                params![note, id, token, owner, now - SCREEN_WAITS_MS],
            )? > 0;
            if claimed {
                c.execute(
                    "DELETE FROM note_recordings WHERE preview_id = ?1 AND note_id <> '' AND token NOT IN (SELECT token FROM note_recordings WHERE preview_id = ?1 AND note_id <> '' ORDER BY at DESC, token LIMIT ?2)",
                    params![id, crate::recording::KEPT as i64],
                )?;
                prune_replay_assets(c, Pruned::Preview(id))?;
            }
            Ok::<_, Error>(claimed)
        })
    }

    /// The notes of `id` that have a recording.
    pub fn recorded_notes(&self, id: &str) -> Result<std::collections::HashSet<String>> {
        let ids: Vec<String> = self.db.read(|c| c.query("SELECT note_id FROM note_recordings WHERE preview_id = ? AND note_id <> ''", [id], |r| r.get(0)))?;
        Ok(ids.into_iter().collect())
    }

    /// A note's recording, opened: its JSON, the service whose page sent it, whose it is (`team`,
    /// or `share:<id>`), and its token (what its replay assets are kept under). `None` when
    /// there's none, or it doesn't open with this key.
    pub fn note_recording(&self, id: &str, note: &str) -> Result<Option<KeptNoteRecording>> {
        let row: Option<(String, String, String, String)> = self.db.read(|c| c.query_row("SELECT token, sealed, service, owner FROM note_recordings WHERE preview_id = ? AND note_id = ? AND note_id <> ''", [id, note], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?;
        let (Some((token, sealed, service, owner)), Some(sealer)) = (row, self.sealer.get()) else { return Ok(None) };
        Ok(sealer.open(&recording_aad(id, &token), &sealed).and_then(|packed| crate::recording::unpack(&packed)).map(|json| KeptNoteRecording { json, service, owner, token }))
    }

    /// A note's recording, gone (its note is: [`Store::resolve_note`] drops a resolved one's).
    pub fn drop_recording(&self, id: &str, note: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM note_recordings WHERE preview_id = ? AND note_id = ? AND note_id <> ''", params![id, note])?;
            prune_replay_assets(c, Pruned::Preview(id)).map_err(Error::from)
        })
    }

    /// Keep one of recording `rec`'s pictures or fonts (`slot`, [`crate::recording::assets::Kind::slot`]),
    /// as its service answered it (`kind`: its type, checked: [`crate::recording::assets::served_as`]),
    /// once a preview by its digest: a recording that shows one the preview has already shares
    /// it, and nothing more is counted. A kept session's new one is counted against its
    /// project's [`crate::recording::PROJECT_SESSION_BYTES`] with the sessions (each asset its
    /// sessions show once), and isn't kept past it. Only while `rec` is kept, in the same write.
    pub fn keep_replay_asset(&self, id: &str, rec: &str, slot: &str, kind: &str, bytes: &[u8]) -> Result<AssetKept> {
        let Some(sealer) = self.sealer.get() else { return Ok(AssetKept::Gone) };
        let Some(digest) = self.replay_asset_digest(id, bytes)? else { return Ok(AssetKept::Gone) };
        let aad = replay_asset_aad(id, &digest);
        let had: bool = self.db.read(|c| c.query_row("SELECT COUNT(*) FROM replay_assets WHERE preview_id = ? AND digest = ?", [id, &digest], |r| r.get::<_, i64>(0)))? > 0;
        let sealed = (!had).then(|| sealer.seal_bytes(&aad, bytes));
        let now = self.now_ms()?;
        self.db.write(|c| {
            let note: i64 = c.query_row("SELECT COUNT(*) FROM note_recordings WHERE preview_id = ? AND token = ?", [id, rec], |r| r.get(0))?;
            let project: Option<String> = c.query_row("SELECT project_id FROM sessions WHERE preview_id = ? AND id = ?", [id, rec], |r| r.get(0)).optional()?;
            if note == 0 && project.is_none() {
                return Ok::<_, Error>(AssetKept::Gone);
            }
            let used: i64 = c.query_row("SELECT COUNT(*) FROM replay_asset_uses WHERE preview_id = ? AND rec = ? AND slot = ?", [id, rec, slot], |r| r.get(0))?;
            if used > 0 {
                return Ok(AssetKept::Shared);
            }
            let stored: Option<i64> = c.query_row("SELECT stored FROM replay_assets WHERE preview_id = ? AND digest = ?", [id, &digest], |r| r.get(0)).optional()?;
            // Sealed again only when it went between the read and this write.
            let sealed = match (&stored, &sealed) {
                (None, None) => Some(sealer.seal_bytes(&aad, bytes)),
                (None, Some(s)) => Some(s.clone()),
                (Some(_), _) => None,
            };
            let adds = stored.unwrap_or_else(|| sealed.as_ref().map_or(0, |s| s.len() as i64));
            if let Some(project) = &project {
                let counted: i64 = c.query_row(
                    "SELECT COUNT(*) FROM replay_asset_uses u JOIN sessions s ON s.preview_id = u.preview_id AND s.id = u.rec WHERE u.preview_id = ? AND u.digest = ?",
                    [id, &digest],
                    |r| r.get(0),
                )?;
                if counted == 0 && project_session_bytes(c, project)? + adds > crate::recording::PROJECT_SESSION_BYTES as i64 {
                    return Ok(AssetKept::Over);
                }
            }
            if let Some(sealed) = &sealed {
                c.execute(
                    "INSERT INTO replay_assets (preview_id, digest, kind, size, stored, sealed, at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (preview_id, digest) DO NOTHING",
                    params![id, digest, kind, bytes.len() as i64, sealed.len() as i64, sealed, now],
                )?;
            }
            c.execute("INSERT INTO replay_asset_uses (preview_id, rec, slot, digest) VALUES (?, ?, ?, ?) ON CONFLICT (preview_id, rec, slot) DO NOTHING", params![id, rec, slot, digest])?;
            Ok(if stored.is_some() { AssetKept::Shared } else { AssetKept::New })
        })
    }

    /// The digest preview `id`'s replay assets keep `bytes` by (HMAC-SHA-256 under its key):
    /// `None` when its key doesn't open with this deployment key.
    pub fn replay_asset_digest(&self, id: &str, bytes: &[u8]) -> Result<Option<String>> {
        use roll_crypto::hmac::Mac as _;
        let Some(key) = self.replay_asset_key(id)? else { return Ok(None) };
        let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&key).map_err(|e| Error::Internal(e.to_string()))?;
        mac.update(bytes);
        Ok(Some(hex::encode(mac.finalize().into_bytes())))
    }

    /// The replay asset preview `id` keeps by `digest` ([`Store::replay_asset_digest`]): its
    /// type and bytes, or `None` when it keeps none (gone with its last recording) or it doesn't
    /// open with this key.
    pub fn replay_asset_by_digest(&self, id: &str, digest: &str) -> Result<Option<(String, Vec<u8>)>> {
        let row: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT kind, sealed FROM replay_assets WHERE preview_id = ? AND digest = ?", [id, digest], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let (Some((kind, sealed)), Some(sealer)) = (row, self.sealer.get()) else { return Ok(None) };
        Ok(sealer.open_bytes(&replay_asset_aad(id, digest), &sealed).map(|b| (kind, b)))
    }

    /// Why recording `rec`'s picture or font at `slot` wasn't kept (`why`: a reason roll wrote,
    /// never the page's words), only while `rec` is kept, in the same write.
    pub fn skip_replay_asset(&self, id: &str, rec: &str, slot: &str, why: &str) -> Result<()> {
        let why: String = why.chars().take(200).collect();
        self.db.write(|c| {
            c.execute(
                "INSERT INTO replay_asset_skips (preview_id, rec, slot, why) \
                 SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM note_recordings WHERE preview_id = ?1 AND token = ?2) OR EXISTS (SELECT 1 FROM sessions WHERE preview_id = ?1 AND id = ?2) \
                 ON CONFLICT (preview_id, rec, slot) DO UPDATE SET why = excluded.why",
                params![id, rec, slot, why],
            )?;
            Ok::<_, Error>(())
        })
    }

    /// Why recording `rec`'s picture or font at `slot` wasn't kept, when roll said.
    pub fn replay_asset_skip(&self, id: &str, rec: &str, slot: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT why FROM replay_asset_skips WHERE preview_id = ? AND rec = ? AND slot = ?", [id, rec, slot], |r| r.get(0)).optional())?)
    }

    /// The preview's key for its replay assets' digests, made the first time: `None` when it
    /// doesn't open with this deployment key.
    fn replay_asset_key(&self, id: &str) -> Result<Option<Vec<u8>>> {
        use base64::Engine as _;
        let Some(sealer) = self.sealer.get() else { return Ok(None) };
        let read = || self.db.read(|c| c.query_row("SELECT sealed FROM replay_asset_keys WHERE preview_id = ?", [id], |r| r.get::<_, String>(0)).optional());
        let sealed = match read()? {
            Some(s) => s,
            None => {
                let mut key = [0u8; 32];
                roll_crypto::random(&mut key);
                let fresh = sealer.seal(&replay_asset_key_aad(id), &base64::engine::general_purpose::STANDARD.encode(key));
                self.db.write(|c| c.execute("INSERT INTO replay_asset_keys (preview_id, sealed) VALUES (?, ?) ON CONFLICT (preview_id) DO NOTHING", params![id, fresh]).map_err(Error::from))?;
                read()?.ok_or_else(|| Error::Internal("no replay asset key".into()))?
            }
        };
        Ok(sealer.open(&replay_asset_key_aad(id), &sealed).and_then(|k| base64::engine::general_purpose::STANDARD.decode(k).ok()).filter(|k| k.len() == 32))
    }

    /// The picture or font recording `rec` shows at `slot`, as kept: its type and bytes. `None`
    /// when it has none kept there, or it doesn't open with this key.
    pub fn replay_asset(&self, id: &str, rec: &str, slot: &str) -> Result<Option<(String, Vec<u8>)>> {
        let row: Option<(String, String, String)> = self.db.read(|c| {
            c.query_row(
                "SELECT a.digest, a.kind, a.sealed FROM replay_asset_uses u JOIN replay_assets a ON a.preview_id = u.preview_id AND a.digest = u.digest WHERE u.preview_id = ? AND u.rec = ? AND u.slot = ?",
                [id, rec, slot],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })?;
        let (Some((digest, kind, sealed)), Some(sealer)) = (row, self.sealer.get()) else { return Ok(None) };
        Ok(sealer.open_bytes(&replay_asset_aad(id, &digest), &sealed).map(|b| (kind, b)))
    }

    /// How many replay assets preview `id` keeps, and their sealed bytes.
    pub fn replay_assets_kept(&self, id: &str) -> Result<(usize, i64)> {
        Ok(self.db.read(|c| c.query_row("SELECT COUNT(*), COALESCE(SUM(stored), 0) FROM replay_assets WHERE preview_id = ?", [id], |r| Ok((r.get::<_, i64>(0)? as usize, r.get(1)?))))?)
    }

    /// A kept session's recording (`session` of preview `id`, kept after `since`) becomes `note`'s,
    /// cut at `at` on its clock ([`crate::recording::until`]): a note has one once, the latest
    /// [`crate::recording::KEPT`] notes' kept per preview. Whether it did (`false`: no such
    /// session, or the note has one).
    pub fn note_recording_from_session(&self, id: &str, session: &str, since: i64, note: &str, at: u64) -> Result<bool> {
        let Some(sealer) = self.sealer.get() else { return Ok(false) };
        let Some(kept) = self.session(id, session, since)? else { return Ok(false) };
        let Some(json) = crate::recording::until(&kept.json, at) else { return Ok(false) };
        let now = self.now_ms()?;
        let token = format!("rrc_{}", new_token());
        let sealed = sealer.seal(&recording_aad(id, &token), &crate::recording::pack(&json));
        self.db.write(|c| {
            let taken: i64 = c.query_row("SELECT COUNT(*) FROM note_recordings WHERE preview_id = ? AND note_id = ?", [id, note], |r| r.get(0))?;
            if taken > 0 {
                return Ok::<_, Error>(false);
            }
            c.execute(
                "INSERT INTO note_recordings (preview_id, token, owner, visitor, service, size, sealed, at, note_id) VALUES (?, ?, 'team', '', ?, ?, ?, ?, ?)",
                params![id, token, kept.service, json.len() as i64, sealed, now, note],
            )?;
            // It shows what the session shows: the same assets, kept once.
            c.execute(
                "INSERT INTO replay_asset_uses (preview_id, rec, slot, digest) SELECT preview_id, ?1, slot, digest FROM replay_asset_uses WHERE preview_id = ?2 AND rec = ?3 ON CONFLICT (preview_id, rec, slot) DO NOTHING",
                params![token, id, session],
            )?;
            c.execute(
                "DELETE FROM note_recordings WHERE preview_id = ?1 AND note_id <> '' AND token NOT IN (SELECT token FROM note_recordings WHERE preview_id = ?1 AND note_id <> '' ORDER BY at DESC, token LIMIT ?2)",
                params![id, crate::recording::KEPT as i64],
            )?;
            prune_replay_assets(c, Pruned::Preview(id))?;
            Ok(true)
        })
    }

    // ── sessions: team visitors' session replays kept without a note ──

    /// Keep a team visitor's session (cleaned: [`crate::recording::clean`]), sealed with the
    /// deployment key and bound to its preview and row, then hold the caps in the same write:
    /// nothing of the project's past `days`, at most [`crate::recording::SESSIONS_KEPT`] a preview
    /// (of them [`crate::recording::SAMPLED_KEPT`] sampled ones), and
    /// [`crate::recording::PROJECT_SESSION_BYTES`] sealed a project, the oldest going first and
    /// sampled ones before those where something went wrong. The project's `sessions` rule is
    /// read again in that write: one turned off while this was read keeps nothing (turning it off
    /// deletes in a write of its own). Its id, or `None` without the key or with the rule off.
    pub fn keep_session(&self, k: &NewSession<'_>, json: &str) -> Result<Option<String>> {
        let Some(sealer) = self.sealer.get() else { return Ok(None) };
        let now = self.now_ms()?;
        let sid = format!("pvs_{}", new_token());
        let sealed = sealer.seal(&session_aad(k.preview, &sid), &crate::recording::pack(json));
        let log = sealer.seal(&session_log_aad(k.preview, &sid), &serde_json::to_string(k.log).map_err(|e| Error::Internal(e.to_string()))?);
        let why = k.why.join(",");
        let top_status = k.log.did.iter().filter(|d| d.k == "status").filter_map(|d| d.v.parse::<i64>().ok()).max().unwrap_or(0);
        let errors = k.log.errors.len() as i64;
        let kept = self.db.write(|c| {
            let raw: Option<String> = c.query_row("SELECT json FROM settings WHERE project_id = ?", [k.project], |r| r.get(0)).optional()?;
            let rule = raw.and_then(|s| Settings::parse(&s)).map(|s| s.sessions).unwrap_or_default();
            if !rule.on {
                return Ok::<_, Error>(false);
            }
            c.execute("DELETE FROM sessions WHERE project_id = ? AND at <= ?", params![k.project, now - days_ms(rule.days)])?;
            c.execute(
                "INSERT INTO sessions (preview_id, project_id, id, user_id, handle, service, path, why, ms, size, stored, sealed, log, errors, top_status, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![k.preview, k.project, sid, k.user, k.handle, k.service, k.path, why, k.ms as i64, json.len() as i64, (sealed.len() + log.len()) as i64, sealed, log, errors, top_status, now],
            )?;
            c.execute(
                "DELETE FROM sessions WHERE preview_id = ?1 AND why = '' AND id NOT IN (SELECT id FROM sessions WHERE preview_id = ?1 AND why = '' ORDER BY at DESC, id LIMIT ?2)",
                params![k.preview, crate::recording::SAMPLED_KEPT as i64],
            )?;
            c.execute(
                "DELETE FROM sessions WHERE preview_id = ?1 AND id NOT IN (SELECT id FROM sessions WHERE preview_id = ?1 ORDER BY why <> '' DESC, at DESC, id LIMIT ?2)",
                params![k.preview, crate::recording::SESSIONS_KEPT as i64],
            )?;
            prune_replay_assets(c, Pruned::Project(k.project))?;
            // The project's bytes (its sessions', the assets they show, each once, and its failed
            // flows' runs' recordings): the oldest go, sampled ones first, until it's under its cap.
            hold_session_bytes(c, k.project)?;
            Ok(true)
        })?;
        Ok(kept.then_some(sid))
    }

    /// A preview's kept sessions kept after `since` (ms), newest first, without their recordings.
    pub fn sessions(&self, id: &str, since: i64) -> Result<Vec<crate::Session>> {
        Ok(self.db.read(|c| {
            c.query("SELECT id, handle, service, path, why, ms, size, at FROM sessions WHERE preview_id = ? AND at > ? ORDER BY at DESC, id", params![id, since], |r| {
                let why: String = r.get(4)?;
                Ok(crate::Session { id: r.get(0)?, by: r.get(1)?, service: r.get(2)?, path: r.get(3)?, why: why.split(',').filter(|w| !w.is_empty()).map(str::to_string).collect(), ms: r.get(5)?, size: r.get(6)?, at: r.get(7)?, link: String::new() })
            })
        })?)
    }

    /// A project's kept sessions on `previews` (those the caller reads, and the list's `preview` and
    /// `branch`: never another's, so neither a row, a page's `next` nor its paging says anything of
    /// one) that pass `f`, newest first (by time, then id), without their recordings, `limit` of
    /// them from `f.after` on.
    pub fn project_sessions(&self, project: &str, previews: &[String], f: &SessionFilter, limit: usize) -> Result<Vec<ProjectSessionRow>> {
        if previews.is_empty() {
            return Ok(Vec::new());
        }
        let (after_at, after_id) = f.after.clone().unwrap_or((i64::MAX, String::new()));
        let why_like = format!("%,{},%", f.why);
        let (error, status) = f.narrows();
        let (until, limit, error, status) = (f.until.unwrap_or(i64::MAX), limit as i64, error as i64, i64::from(status));
        let marks = (13..13 + previews.len()).map(|n| format!("?{n}")).collect::<Vec<_>>().join(", ");
        Ok(self.db.read(|c| {
            let mut args: Vec<&dyn code_sql::ToValue> = vec![&project, &f.since, &until, &f.by, &f.path, &f.why, &why_like, &after_at, &after_id, &limit, &error, &status];
            args.extend(previews.iter().map(|p| p as &dyn code_sql::ToValue));
            c.query(
                &format!(
                    "SELECT preview_id, id, handle, service, path, why, ms, size, at, log FROM sessions WHERE project_id = ?1 AND preview_id IN ({marks}) AND at > ?2 AND at <= ?3 \
                     AND (?4 = '' OR handle = ?4) AND (?5 = '' OR path = ?5) AND (?6 = '' OR (?6 = 'sample' AND why = '') OR (',' || why || ',') LIKE ?7) \
                     AND (?11 = 0 OR errors > 0) AND top_status >= ?12 \
                     AND (at < ?8 OR (at = ?8 AND id < ?9)) ORDER BY at DESC, id DESC LIMIT ?10"
                ),
                &args[..],
                |r| {
                    let why: String = r.get(5)?;
                    let session = crate::Session { id: r.get(1)?, by: r.get(2)?, service: r.get(3)?, path: r.get(4)?, why: why.split(',').filter(|w| !w.is_empty()).map(str::to_string).collect(), ms: r.get(6)?, size: r.get(7)?, at: r.get(8)?, link: String::new() };
                    Ok(ProjectSessionRow { preview: r.get(0)?, session, sealed_log: r.get(9)? })
                },
            )
        })?)
    }

    /// A kept session as if kept at `at` (ms), for tests that list sessions in time.
    #[cfg(test)]
    pub(crate) fn kept_at(&self, preview: &str, id: &str, at: i64) {
        self.db.write(|c| c.execute("UPDATE sessions SET at = ? WHERE preview_id = ? AND id = ?", params![at, preview, id]).map_err(Error::from)).unwrap();
    }

    /// The people a project's sessions kept after `since` are of, by preview (`(preview, handle)`).
    pub fn session_people(&self, project: &str, since: i64) -> Result<Vec<(String, String)>> {
        Ok(self.db.read(|c| c.query("SELECT DISTINCT preview_id, handle FROM sessions WHERE project_id = ? AND at > ?", params![project, since], |r| Ok((r.get(0)?, r.get(1)?))))?)
    }

    /// A saved filter of `project`'s sessions (`filter`: its fields, checked by the caller), made by
    /// `by`: a name once a project, at most [`SAVED_FILTERS`] of them (409 past either).
    pub fn save_session_filter(&self, project: &str, name: &str, filter: &serde_json::Value, by: &str) -> Result<SavedFilter> {
        let saved = SavedFilter { id: format!("pvsf_{}", new_token()), name: name.to_string(), filter: filter.clone(), by: by.to_string(), at: self.now_ms()? };
        let json = json_of(filter)?;
        // Listed in the order they were made: one saved in the same millisecond as the project's
        // newest is a millisecond after it, so `at` never ties within a project.
        let at = self.db.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM session_filters WHERE project_id = ?", [project], |r| r.get(0))?;
            if n >= SAVED_FILTERS {
                return Err(Error::Conflict(format!("the project has {SAVED_FILTERS} saved filters: delete one first")));
            }
            if c.query_row("SELECT 1 FROM session_filters WHERE project_id = ? AND name = ?", [project, name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict(format!("the project has a filter named {name:?}")));
            }
            let newest: Option<i64> = c.query_row("SELECT MAX(at) FROM session_filters WHERE project_id = ?", [project], |r| r.get(0))?;
            let at = saved.at.max(newest.map_or(0, |t| t + 1));
            c.execute("INSERT INTO session_filters (project_id, id, name, filter, made_by, at) VALUES (?, ?, ?, ?, ?, ?)", params![project, saved.id, saved.name, json, saved.by, at])?;
            Ok(at)
        })?;
        Ok(SavedFilter { at, ..saved })
    }

    /// `project`'s saved filters of its sessions, in the order they were made.
    pub fn session_filters(&self, project: &str) -> Result<Vec<SavedFilter>> {
        Ok(self.db.read(|c| {
            c.query("SELECT id, name, filter, made_by, at FROM session_filters WHERE project_id = ? ORDER BY at, id", [project], |r| {
                let filter: String = r.get(2)?;
                Ok(SavedFilter { id: r.get(0)?, name: r.get(1)?, filter: serde_json::from_str(&filter).unwrap_or_default(), by: r.get(3)?, at: r.get(4)? })
            })
        })?)
    }

    /// A saved filter of `project`'s gone (404 when it has none of that id).
    pub fn delete_session_filter(&self, project: &str, id: &str) -> Result<()> {
        let n = self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM session_filters WHERE project_id = ? AND id = ?", [project, id])?))?;
        if n == 0 {
            return Err(Error::NotFound("no such saved filter".into()));
        }
        Ok(())
    }

    /// A row's timeline summary, opened: empty for one kept before sessions had one, or one that
    /// doesn't open with this key.
    pub fn session_log(&self, row: &ProjectSessionRow) -> crate::recording::LogSummary {
        let opened = self.sealer.get().filter(|_| !row.sealed_log.is_empty()).and_then(|s| s.open(&session_log_aad(&row.preview, &row.session.id), &row.sealed_log));
        opened.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
    }

    /// A kept session's recording, opened (kept after `since`): `None` when there's none, or it
    /// doesn't open with this key.
    pub fn session(&self, id: &str, session: &str, since: i64) -> Result<Option<KeptSession>> {
        let row: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT sealed, service FROM sessions WHERE preview_id = ? AND id = ? AND at > ?", params![id, session, since], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let (Some((sealed, service)), Some(sealer)) = (row, self.sealer.get()) else { return Ok(None) };
        Ok(sealer.open(&session_aad(id, session), &sealed).and_then(|packed| crate::recording::unpack(&packed)).map(|json| KeptSession { json, service }))
    }

    /// Flow `flow`'s last run's recording, opened, with the preview it ran on: `None` when its last
    /// run kept none, or it doesn't open with this key.
    pub fn flow_recording(&self, project: &str, flow: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, i64, String)> = self.db.read(|c| c.query_row("SELECT preview_id, run_at, sealed FROM flow_recordings WHERE project_id = ? AND flow_id = ?", [project, flow], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?;
        let (Some((preview, run_at, sealed)), Some(sealer)) = (row, self.sealer.get()) else { return Ok(None) };
        Ok(sealer.open(&flow_recording_aad(project, flow, run_at), &sealed).and_then(|packed| crate::recording::unpack(&packed)).map(|json| (json, preview)))
    }

    /// The handle a signed-in visitor of preview `id` goes by (`visits`), or their id.
    pub fn visit_handle(&self, id: &str, user: &str) -> Result<String> {
        let handle: Option<String> = self.db.read(|c| c.query_row("SELECT handle FROM visits WHERE preview_id = ? AND user_id = ?", [id, user], |r| r.get(0)).optional())?;
        Ok(handle.filter(|h| !h.is_empty()).unwrap_or_else(|| user.to_string()))
    }

    /// Every project's sessions past its `days` gone (the timer pass's housekeeping): what a read
    /// never shows doesn't stay on disk either. How many went.
    pub fn expire_sessions(&self) -> Result<usize> {
        let projects: Vec<String> = self.db.read(|c| c.query("SELECT DISTINCT project_id FROM sessions", params![], |r| r.get(0)))?;
        let now = self.now_ms()?;
        let mut gone = 0;
        for p in projects {
            let rule = match self.settings(&p) {
                // How long it keeps them isn't known: none goes, and none is shown.
                Err(Error::RulesUnread { .. }) => continue,
                read => read?.sessions,
            };
            gone += self.db.write(|c| {
                let n = if rule.on {
                    c.execute("DELETE FROM sessions WHERE project_id = ? AND at <= ?", params![p, now - days_ms(rule.days)])?
                } else {
                    c.execute("DELETE FROM sessions WHERE project_id = ?", [&p])?
                };
                prune_replay_assets(c, Pruned::Project(&p))?;
                Ok::<_, Error>(n)
            })?;
        }
        Ok(gone)
    }

    // ── note_drafts: a note a reviewer wrote on the page, waiting for roll's window to post it ──

    /// Keep a note's draft (bounded: [`crate::notes::Draft::read`]) a team reviewer's page sent,
    /// sealed with the deployment key and bound to its preview and row, for roll's window to
    /// read and post: as long as a picture waits ([`SCREEN_WAITS_MS`]), at most
    /// [`crate::notes::DRAFTS_WAITING`] waiting per visitor. Its token, or `None` without the
    /// key (nothing is kept in the clear).
    pub fn keep_draft(&self, id: &str, visitor: &str, draft: &crate::notes::Draft) -> Result<Option<String>> {
        let Some(sealer) = self.sealer.get() else { return Ok(None) };
        let now = self.now_ms()?;
        let token = format!("rdr_{}", new_token());
        let json = serde_json::to_string(draft).map_err(|e| Error::Internal(e.to_string()))?;
        let sealed = sealer.seal(&draft_aad(id, &token), &json);
        self.db.write(|c| {
            c.execute("DELETE FROM note_drafts WHERE at <= ?", [now - SCREEN_WAITS_MS])?;
            c.execute("INSERT INTO note_drafts (preview_id, token, visitor, sealed, at) VALUES (?, ?, ?, ?, ?)", params![id, token, visitor, sealed, now])?;
            c.execute(
                "DELETE FROM note_drafts WHERE preview_id = ? AND visitor = ? AND note_id = '' AND token NOT IN (SELECT token FROM note_drafts WHERE preview_id = ? AND visitor = ? AND note_id = '' ORDER BY at DESC, token LIMIT ?)",
                params![id, visitor, id, visitor, crate::notes::DRAFTS_WAITING as i64],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok(Some(token))
    }

    /// A waiting draft, opened: read as often as roll's window asks (a reload, a sign-in on the
    /// way), until its note claims it or its half hour ends. `None` when there's none, or it
    /// doesn't open with this key.
    pub fn draft(&self, id: &str, token: &str) -> Result<Option<crate::notes::Draft>> {
        let now = self.now_ms()?;
        let sealed: Option<String> = self.db.read(|c| c.query_row("SELECT sealed FROM note_drafts WHERE preview_id = ? AND token = ? AND note_id = '' AND at > ?", params![id, token, now - SCREEN_WAITS_MS], |r| r.get(0)).optional())?;
        let (Some(sealed), Some(sealer)) = (sealed, self.sealer.get()) else { return Ok(None) };
        Ok(sealer.open(&draft_aad(id, token), &sealed).and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// A waiting draft became `note`: a token once. Its words go (the note has them); what stays
    /// until its half hour ends is that it was posted ([`Store::draft_posted`]). Whether it did.
    pub fn claim_draft(&self, id: &str, token: &str, note: &str) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE note_drafts SET note_id = ?1, sealed = '' WHERE preview_id = ?2 AND token = ?3 AND note_id = '' AND at > ?4", params![note, id, token, now - SCREEN_WAITS_MS])? > 0))
    }

    /// Whether a draft's note was posted, for the page that sent it: `None` once it's gone (its
    /// half hour ended, or it never was).
    pub fn draft_posted(&self, id: &str, token: &str) -> Result<Option<bool>> {
        let now = self.now_ms()?;
        let note: Option<String> = self.db.read(|c| c.query_row("SELECT note_id FROM note_drafts WHERE preview_id = ? AND token = ? AND at > ?", params![id, token, now - SCREEN_WAITS_MS], |r| r.get(0)).optional())?;
        Ok(note.map(|n| !n.is_empty()))
    }

    // ── git_pulls: the pull request a Git URL service's preview is of (roll apps' `GitPull`) ──

    /// The pull request a preview is of: its number, link and whether it's from a fork, as roll
    /// apps last said. A new head of a fork clears the approval (it was for one head).
    pub fn set_git_pull(&self, id: &str, number: i64, url: &str, fork: bool, head: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute(
                "INSERT INTO git_pulls (preview_id, number, url, fork) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (preview_id) DO UPDATE SET number = excluded.number, url = excluded.url, fork = excluded.fork",
                params![id, number, url, fork],
            )?;
            c.execute("UPDATE git_pulls SET approved_head = NULL, approved_by = NULL WHERE preview_id = ?1 AND approved_head IS DISTINCT FROM ?2", params![id, head])?;
            Ok::<_, Error>(())
        })
    }

    pub fn git_pull(&self, id: &str) -> Result<Option<crate::GitPullView>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT number, url, fork, approved_head, approved_by FROM git_pulls WHERE preview_id = ?", [id], |r| {
                Ok(crate::GitPullView { number: r.get(0)?, url: r.get(1)?, fork: r.get(2)?, approved_head: r.get(3)?, approved_by: r.get(4)? })
            })
            .optional()
        })?)
    }

    /// A writer let this head of a fork's pull request run. Only the head the preview is at:
    /// anything else is a conflict (it moved since the person looked).
    pub fn approve_git_pull(&self, id: &str, head: &str, by: &str) -> Result<()> {
        self.db.write(|c| {
            let at: Option<String> = c.query_row("SELECT head FROM previews WHERE id = ?", [id], |r| r.get(0)).optional()?;
            match at {
                None => return Err(Error::NotFound(format!("no preview {id}"))),
                Some(h) if h != head => return Err(Error::Conflict(format!("the pull request moved on to {}: approve that head", &h[..12.min(h.len())]))),
                Some(_) => {}
            }
            let n = c.execute("UPDATE git_pulls SET approved_head = ?2, approved_by = ?3 WHERE preview_id = ?1 AND fork = 1", params![id, head, by])?;
            if n == 0 {
                return Err(Error::Conflict("only a pull request from a fork waits for an approval".into()));
            }
            Ok(())
        })
    }

    /// What was last posted on a Git URL service's repository for a preview: the status (its sha,
    /// state and description, as one string), the pull request comment's id and its body's hash.
    /// What its holder last read of a preview's running code against main's preview (`kind`:
    /// `slower_routes`), kept so any node shows it.
    pub fn runtime_fact<T: serde::de::DeserializeOwned>(&self, id: &str, kind: &str) -> Result<Option<T>> {
        let json: Option<String> = self.db.read(|c| c.query_row("SELECT json FROM runtime_facts WHERE preview_id = ? AND kind = ?", [id, kind], |r| r.get(0)).optional())?;
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// Keep what its holder read (`None`: nothing to say); whether that changed what was kept.
    /// A step of the timeline of `head` (`start` begins it): once each; a new head starts a new one.
    pub fn mark_step(&self, id: &str, head: &str, step: &str) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let json: Option<String> = c.query_row("SELECT json FROM runtime_facts WHERE preview_id = ? AND kind = 'timeline'", [id], |r| r.get(0)).optional()?;
            let was: Option<crate::Timeline> = json.and_then(|j| serde_json::from_str(&j).ok()).filter(|t: &crate::Timeline| t.head == head);
            let mut t = match was {
                Some(t) if step == "start" || t.steps.iter().any(|x| x.step == step) => return Ok::<_, Error>(()),
                Some(t) => t,
                None => crate::Timeline { head: head.to_string(), started_at: now, steps: Vec::new() },
            };
            if step != "start" {
                t.steps.push(crate::TimelineStep { step: step.to_string(), at: now });
            }
            let json = serde_json::to_string(&t).map_err(|e| Error::Internal(e.to_string()))?;
            c.execute(
                "INSERT INTO runtime_facts (preview_id, kind, json) VALUES (?, 'timeline', ?) ON CONFLICT (preview_id, kind) DO UPDATE SET json = excluded.json",
                params![id, json],
            )?;
            Ok(())
        })
    }

    /// Change a preview's interception record in one write (`f` may run again).
    pub fn update_intercepted(&self, id: &str, f: impl Fn(&mut crate::Intercepted)) -> Result<()> {
        self.db.write(|c| {
            let json: Option<String> = c.query_row("SELECT json FROM runtime_facts WHERE preview_id = ? AND kind = 'intercepted'", [id], |r| r.get(0)).optional()?;
            let mut x: crate::Intercepted = json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
            f(&mut x);
            let json = serde_json::to_string(&x).map_err(|e| Error::Internal(e.to_string()))?;
            c.execute(
                "INSERT INTO runtime_facts (preview_id, kind, json) VALUES (?, 'intercepted', ?) ON CONFLICT (preview_id, kind) DO UPDATE SET json = excluded.json",
                params![id, json],
            )?;
            Ok::<_, Error>(())
        })
    }

    pub fn set_runtime_fact<T: serde::Serialize>(&self, id: &str, kind: &str, fact: Option<&T>) -> Result<bool> {
        let json = fact.map(serde_json::to_string).transpose().map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            let was: Option<String> = c.query_row("SELECT json FROM runtime_facts WHERE preview_id = ? AND kind = ?", [id, kind], |r| r.get(0)).optional()?;
            if was == json {
                return Ok::<_, Error>(false);
            }
            match &json {
                Some(j) => c.execute("INSERT INTO runtime_facts (preview_id, kind, json) VALUES (?1, ?2, ?3) ON CONFLICT (preview_id, kind) DO UPDATE SET json = excluded.json", params![id, kind, j])?,
                None => c.execute("DELETE FROM runtime_facts WHERE preview_id = ? AND kind = ?", [id, kind])?,
            };
            Ok(true)
        })
    }

    pub fn git_report(&self, id: &str) -> Result<(Option<String>, Option<i64>, Option<String>)> {
        Ok(self.db.read(|c| c.query_row("SELECT status, comment_id, comment_hash FROM git_reports WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?.unwrap_or((None, None, None)))
    }

    pub fn set_git_report(&self, id: &str, status: Option<&str>, comment: Option<(i64, &str)>) -> Result<()> {
        self.db.write(|c| {
            c.execute("INSERT INTO git_reports (preview_id) VALUES (?1) ON CONFLICT (preview_id) DO NOTHING", [id])?;
            if let Some(s) = status {
                c.execute("UPDATE git_reports SET status = ?2 WHERE preview_id = ?1", params![id, s])?;
            }
            if let Some((cid, hash)) = comment {
                c.execute("UPDATE git_reports SET comment_id = ?2, comment_hash = ?3 WHERE preview_id = ?1", params![id, cid, hash])?;
            }
            Ok::<_, Error>(())
        })
    }

    /// The comment a Git URL service's previews keep on pull request `number` of `repo`, whichever
    /// project's preview posted it: the next project to speak for the service edits the same one.
    pub fn pull_comment(&self, service: &str, repo: &str, number: i64) -> Result<Option<i64>> {
        Ok(self.db.read(|c| c.query_row("SELECT comment_id FROM pull_comments WHERE service = ? AND repo = ? AND number = ?", params![service, repo, number], |r| r.get(0)).optional())?)
    }

    pub fn set_pull_comment(&self, service: &str, repo: &str, number: i64, comment_id: i64) -> Result<()> {
        self.db.write(|c| {
            c.execute("INSERT INTO pull_comments (service, repo, number, comment_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (service, repo, number) DO UPDATE SET comment_id = excluded.comment_id", params![service, repo, number, comment_id])?;
            Ok::<_, Error>(())
        })
    }

    // ── leases: the dynamic credentials a service started with (roll secrets'; ids only) ──

    /// Lease ids a start of `service` was given, each thought to end `expires_at` (ms) until a
    /// renewal says otherwise.
    pub fn add_leases(&self, id: &str, service: &str, leases: &[String], expires_at: i64) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            for l in leases {
                c.execute(
                    "INSERT INTO leases (preview_id, service, lease, issued_at, expires_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (preview_id, lease) DO NOTHING",
                    params![id, service, l, now, expires_at],
                )?;
            }
            Ok::<_, Error>(())
        })
    }

    /// Every lease held, `id`'s only when given.
    pub fn leases(&self, id: Option<&str>) -> Result<Vec<crate::LeaseRow>> {
        let row = |r: &code_sql::Row<'_>| Ok(crate::LeaseRow { preview: r.get(0)?, service: r.get(1)?, lease: r.get(2)?, issued_at: r.get(3)?, expires_at: r.get(4)? });
        Ok(self.db.read(|c| match id {
            Some(id) => c.query("SELECT preview_id, service, lease, issued_at, expires_at FROM leases WHERE preview_id = ? ORDER BY issued_at", [id], row),
            None => c.query("SELECT preview_id, service, lease, issued_at, expires_at FROM leases ORDER BY issued_at", (), row),
        })?)
    }

    pub fn set_lease_expiry(&self, id: &str, lease: &str, expires_at: i64) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE leases SET expires_at = ? WHERE preview_id = ? AND lease = ?", params![expires_at, id, lease]).map(drop))?;
        Ok(())
    }

    pub fn drop_lease(&self, id: &str, lease: &str) -> Result<()> {
        self.db.write(|c| c.execute("DELETE FROM leases WHERE preview_id = ? AND lease = ?", params![id, lease]).map(drop))?;
        Ok(())
    }

    /// A link that opens the preview until `expires_at` (Vercel's shareable links), on a token of
    /// its own: only its SHA-256 is kept, so the token is in the answer once. At most
    /// [`SHARES_MAX`] live ones.
    #[allow(clippy::too_many_arguments)]
    pub fn create_share(&self, id: &str, expires_at: i64, by: &str, maker: Option<&str>, label: &str, notes: bool) -> Result<(crate::Share, String)> {
        let now = self.now_ms()?;
        let token = format!("rps_{}", new_token());
        let sid = format!("shr_{}", &new_token()[..12]);
        let hash = bypass_hash(&token);
        self.db.write(|c| {
            let live: i64 = c.query_row("SELECT COUNT(*) FROM shares WHERE preview_id = ? AND path IS NULL AND revoked = 0 AND expires_at > ?", params![id, now], |r| r.get(0))?;
            if live as usize >= SHARES_MAX {
                return Err(Error::Conflict(format!("the preview has {SHARES_MAX} live share links: revoke one first")));
            }
            c.execute(
                "INSERT INTO shares (id, preview_id, hash, expires_at, created_by, created_at, maker, maker_checked, label, notes) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![sid, id, hash, expires_at, by, now, maker, now, label, notes as i64],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok((crate::Share { id: sid, expires_at, created_by: by.to_string(), created_at: now, revoked: false, label: label.to_string(), notes }, token))
    }

    /// The preview's share links, newest first (never their tokens).
    pub fn shares(&self, id: &str) -> Result<Vec<crate::Share>> {
        Ok(self.db.read(|c| {
            c.query("SELECT id, expires_at, created_by, created_at, revoked, label, notes FROM shares WHERE preview_id = ? AND path IS NULL ORDER BY created_at DESC", [id], |r| {
                Ok(crate::Share { id: r.get(0)?, expires_at: r.get(1)?, created_by: r.get(2)?, created_at: r.get(3)?, revoked: r.get::<_, i64>(4)? != 0, label: r.get(5)?, notes: r.get::<_, i64>(6)? != 0 })
            })
        })?)
    }

    pub fn revoke_share(&self, id: &str, share: &str) -> Result<()> {
        let n = self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE shares SET revoked = 1 WHERE preview_id = ? AND id = ?", params![id, share])?))?;
        if n == 0 {
            return Err(Error::NotFound(format!("no share link {share}")));
        }
        Ok(())
    }

    /// A webhook URL for `path` of preview `id` (Stripe's or GitHub's, into a private preview):
    /// that path only, for the preview's life, its token in the query. Shown once.
    pub fn create_webhook(&self, id: &str, service: &str, path: &str, by: &str, maker: Option<&str>, label: &str) -> Result<(crate::Webhook, String)> {
        let now = self.now_ms()?;
        let token = format!("rph_{}", new_token());
        let wid = format!("whk_{}", &new_token()[..12]);
        let hash = bypass_hash(&token);
        self.db.write(|c| {
            let live: i64 = c.query_row("SELECT COUNT(*) FROM shares WHERE preview_id = ? AND path IS NOT NULL AND revoked = 0", [id], |r| r.get(0))?;
            if live as usize >= WEBHOOKS_MAX {
                return Err(Error::Conflict(format!("the preview has {WEBHOOKS_MAX} webhook URLs: revoke one first")));
            }
            c.execute(
                "INSERT INTO shares (id, preview_id, hash, expires_at, created_by, created_at, maker, maker_checked, label, notes, path, service) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
                params![wid, id, hash, i64::MAX, by, now, maker, now, label, path, service],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok((crate::Webhook { id: wid, service: service.to_string(), path: path.to_string(), label: label.to_string(), created_by: by.to_string(), created_at: now, revoked: false, hits: 0, last_at: None }, token))
    }

    /// The preview's webhook URLs, newest first (never their tokens).
    pub fn webhooks(&self, id: &str) -> Result<Vec<crate::Webhook>> {
        Ok(self.db.read(|c| {
            c.query("SELECT id, path, label, created_by, created_at, revoked, hits, last_at, service FROM shares WHERE preview_id = ? AND path IS NOT NULL ORDER BY created_at DESC", [id], |r| {
                Ok(crate::Webhook { id: r.get(0)?, service: r.get::<_, Option<String>>(8)?.unwrap_or_default(), path: r.get(1)?, label: r.get(2)?, created_by: r.get(3)?, created_at: r.get(4)?, revoked: r.get::<_, i64>(5)? != 0, hits: r.get(6)?, last_at: r.get(7)? })
            })
        })?)
    }

    pub fn revoke_webhook(&self, id: &str, webhook: &str) -> Result<()> {
        let n = self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE shares SET revoked = 1 WHERE preview_id = ? AND id = ? AND path IS NOT NULL", params![id, webhook])?))?;
        if n == 0 {
            return Err(Error::NotFound(format!("no webhook URL {webhook}")));
        }
        Ok(())
    }

    /// A live webhook URL `token` of preview `id` for exactly `path` of `service` (as a share
    /// link's row, for its maker's check: [`crate::visit::share_visit`]).
    pub fn webhook_live(&self, id: &str, token: &str, service: &str, path: &str) -> Result<Option<LiveShare>> {
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT id, expires_at, maker, maker_checked, label, notes FROM shares WHERE preview_id = ? AND hash = ? AND service = ? AND path = ? AND revoked = 0",
                params![id, bypass_hash(token), service, path],
                |r| Ok(LiveShare { id: r.get(0)?, ends: r.get(1)?, maker: r.get(2)?, maker_checked: r.get(3)?, label: r.get(4)?, notes: false }),
            )
            .optional()
        })?)
    }

    /// The live webhook URLs' (service, path, token SHA-256), for a backend whose gate checks them.
    pub fn webhook_hashes(&self, id: &str) -> Result<Vec<(String, String, String)>> {
        Ok(self.db.read(|c| c.query("SELECT service, path, hash FROM shares WHERE preview_id = ? AND path IS NOT NULL AND service IS NOT NULL AND revoked = 0 ORDER BY created_at", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?)
    }

    /// A request came in by webhook URL `webhook` (how many, and when last: a relaxed write).
    pub fn webhook_hit(&self, webhook: &str, now: i64) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE shares SET hits = hits + 1, last_at = ? WHERE id = ?", params![now, webhook]).map(drop))?;
        Ok(())
    }

    /// A live share link `token` of preview `id` (not revoked, not past).
    pub fn share_live(&self, id: &str, token: &str) -> Result<Option<LiveShare>> {
        let now = self.now_ms()?;
        Ok(self.db.read(|c| {
            c.query_row(
                "SELECT id, expires_at, maker, maker_checked, label, notes FROM shares WHERE preview_id = ? AND hash = ? AND path IS NULL AND revoked = 0 AND expires_at > ?",
                params![id, bypass_hash(token), now],
                |r| Ok(LiveShare { id: r.get(0)?, ends: r.get(1)?, maker: r.get(2)?, maker_checked: r.get(3)?, label: r.get(4)?, notes: r.get::<_, i64>(5)? != 0 }),
            )
            .optional()
        })?)
    }

    /// Mail to send about review `review` (once per review and person), told for `why`.
    pub fn add_tell(&self, id: &str, review: &str, to: &str, subject: &str, text: &str, why: crate::notes::Why) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO note_tells (id, preview_id, review_id, to_handle, subject, text, next_at, why) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![format!("tel_{}", &new_token()[..12]), id, review, to, subject, text, now, why.as_str()],
            )
            .map(drop)
        })?;
        Ok(())
    }

    /// Up to `n` tells that are due, each claimed for `hold` ms (another node doesn't send it
    /// meanwhile).
    pub fn claim_tells(&self, n: usize, hold: i64) -> Result<Vec<Tell>> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let due: Vec<Tell> = c.query(
                "SELECT id, preview_id, to_handle, subject, text, attempts, why FROM note_tells WHERE next_at <= ? ORDER BY next_at LIMIT ?",
                params![now, n as i64],
                |r| Ok(Tell { id: r.get(0)?, preview: r.get(1)?, to: r.get(2)?, subject: r.get(3)?, text: r.get(4)?, attempts: r.get(5)?, why: crate::notes::Why::parse(&r.get::<_, String>(6)?) }),
            )?;
            for d in &due {
                c.execute("UPDATE note_tells SET next_at = ? WHERE id = ?", params![now + hold, d.id])?;
            }
            Ok::<_, Error>(due)
        })
    }

    /// The mail about a preview's notes still to send: `(to, attempts)`.
    pub fn pending_tells(&self, id: &str) -> Result<Vec<(String, i64)>> {
        Ok(self.db.read(|c| c.query("SELECT to_handle, attempts FROM note_tells WHERE preview_id = ? ORDER BY to_handle", [id], |r| Ok((r.get(0)?, r.get(1)?))))?)
    }

    /// Person `person`'s (`usr_…`) own setting for the mail about notes: everything until they
    /// say otherwise.
    pub fn note_mail(&self, person: &str) -> Result<crate::notes::NoteMail> {
        let kept: Option<String> = self.db.read(|c| c.query_row("SELECT mail FROM note_mail_prefs WHERE person = ?", [person], |r| r.get(0)).optional())?;
        Ok(kept.as_deref().and_then(crate::notes::NoteMail::parse).unwrap_or_default())
    }

    /// When `person` last changed their own setting (ms; 0: never). Their unsubscribe links sign
    /// it, so a link made before a later change does nothing.
    pub fn note_mail_changed(&self, person: &str) -> Result<i64> {
        let at: Option<i64> = self.db.read(|c| c.query_row("SELECT updated_at FROM note_mail_prefs WHERE person = ?", [person], |r| r.get(0)).optional())?;
        Ok(at.unwrap_or(0))
    }

    /// Whether an unsubscribe link of `what` that signed `signed` as `person`'s last change still
    /// works: that mail is off, or they haven't changed their settings since (what
    /// [`Self::unsubscribe_mail`] decides, read only).
    pub fn unsubscribe_works(&self, person: &str, signed: i64, what: crate::notes::Unsubscribe) -> Result<bool> {
        let kept: Option<(String, bool, i64)> = self.db.read(|c| c.query_row("SELECT mail, preview_mail, updated_at FROM note_mail_prefs WHERE person = ?", [person], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))).optional())?;
        Ok(kept.is_none_or(|(mail, preview, at)| off_already(what, &mail, preview) || at <= signed))
    }

    /// An unsubscribe link's click: `person`'s mail of `what` (about notes, or about failed
    /// previews) off, unless their settings changed after `signed` (the link's moment of them):
    /// `false` then, and nothing changes. Off already: left as it is (a second click answers the
    /// same), until they turn it back on.
    pub fn unsubscribe_mail(&self, person: &str, signed: i64, what: crate::notes::Unsubscribe) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let kept: Option<(String, bool, i64)> = c.query_row("SELECT mail, preview_mail, updated_at FROM note_mail_prefs WHERE person = ?", [person], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))).optional()?;
            match &kept {
                Some((mail, preview, _)) if off_already(what, mail, *preview) => return Ok::<_, Error>(true),
                Some((.., at)) if *at > signed => return Ok(false),
                _ => {}
            }
            let (mail, preview) = match (what, kept) {
                (crate::notes::Unsubscribe::Notes, k) => (crate::notes::NoteMail::Off.as_str().to_string(), k.is_none_or(|(_, p, _)| p)),
                (crate::notes::Unsubscribe::Failed, k) => (k.map_or_else(|| crate::notes::NoteMail::All.as_str().to_string(), |(m, ..)| m), false),
            };
            c.execute(
                "INSERT INTO note_mail_prefs (person, mail, preview_mail, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT (person) DO UPDATE SET mail = excluded.mail, preview_mail = excluded.preview_mail, updated_at = excluded.updated_at",
                params![person, mail, preview as i64, now],
            )?;
            Ok(true)
        })
    }

    /// Person `person`'s (`usr_…`) own setting for the mail about their pushes' failed previews:
    /// on until they say otherwise.
    pub fn preview_mail(&self, person: &str) -> Result<bool> {
        let kept: Option<i64> = self.db.read(|c| c.query_row("SELECT preview_mail FROM note_mail_prefs WHERE person = ?", [person], |r| r.get(0)).optional())?;
        Ok(kept.is_none_or(|on| on != 0))
    }

    pub fn set_preview_mail(&self, person: &str, on: bool) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO note_mail_prefs (person, mail, preview_mail, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT (person) DO UPDATE SET preview_mail = excluded.preview_mail, updated_at = excluded.updated_at",
                params![person, crate::notes::NoteMail::All.as_str(), on as i64, now],
            )
            .map(drop)
        })?;
        Ok(())
    }

    /// The head whose failure preview `id`'s change's author was last mailed about, if any.
    pub fn failed_told(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT failed_told FROM previews WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional())?.flatten())
    }

    /// Mail to account `to` (`usr_…`) that preview `id` failed at `head`, queued with the tells
    /// ([`Self::claim_tells`]) once a head: the preview's `failed_told` moves to `head` in the
    /// same write (a compare-and-swap), so a retry that fails again, or a second node that saw the
    /// same failure, queues nothing. `false`: told already.
    pub fn add_failed_tell(&self, id: &str, head: &str, to: &str, subject: &str, text: &str) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let moved = c.execute("UPDATE previews SET failed_told = ? WHERE id = ? AND (failed_told IS NULL OR failed_told <> ?)", params![head, id, head])?;
            if moved == 0 {
                return Ok::<_, Error>(false);
            }
            c.execute(
                "INSERT INTO note_tells (id, preview_id, review_id, to_handle, subject, text, next_at, why) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![format!("tel_{}", &new_token()[..12]), id, format!("failed:{head}"), to, subject, text, now, crate::notes::Why::Failed.as_str()],
            )?;
            Ok(true)
        })
    }

    pub fn set_note_mail(&self, person: &str, mail: crate::notes::NoteMail) -> Result<()> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO note_mail_prefs (person, mail, updated_at) VALUES (?, ?, ?) ON CONFLICT (person) DO UPDATE SET mail = excluded.mail, updated_at = excluded.updated_at",
                params![person, mail.as_str(), now],
            )
            .map(drop)
        })?;
        Ok(())
    }

    /// A tell sent (or nobody to tell): gone. Not sent: tried again at `next_at`, or given up.
    pub fn tell_done(&self, id: &str, retry_at: Option<i64>) -> Result<()> {
        self.db.write(|c| match retry_at {
            None => c.execute("DELETE FROM note_tells WHERE id = ?", [id]).map(drop),
            Some(at) => c.execute("UPDATE note_tells SET attempts = attempts + 1, next_at = ? WHERE id = ?", params![at, id]).map(drop),
        })?;
        Ok(())
    }

    /// How many notes guests left through share link `share` since `since`.
    pub fn guest_notes_since(&self, id: &str, share: &str, since: i64) -> Result<usize> {
        Ok(self.db.read(|c| c.query_row("SELECT COUNT(*) FROM guest_notes WHERE preview_id = ? AND share_id = ? AND at > ?", params![id, share, since], |r| r.get::<_, i64>(0)))? as usize)
    }

    /// A place in share link `share`'s hour of guest notes (at most `per_hour`), counted and taken
    /// in one write: its id until the note's review is known ([`Store::fill_guest_slot`]).
    /// One of `counted`'s uploads from a page of `id` ([`crate::notes::UPLOADS_PER_HOUR`] an hour:
    /// `share:<id>` for a share link's guests, `visit:<hash>` for a visit), counted and kept in one
    /// write, so two at once can't both take the last, and at most `preview_per_hour` an hour from
    /// all of `id`'s pages together ([`crate::notes::PREVIEW_UPLOADS_PER_HOUR`]). Whether it may go on.
    pub fn take_upload(&self, id: &str, counted: &str, per_hour: usize, preview_per_hour: usize) -> Result<bool> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            c.execute("DELETE FROM page_uploads WHERE at <= ?", [now - 3_600_000])?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM page_uploads WHERE preview_id = ? AND counted = ? AND at > ?", params![id, counted, now - 3_600_000], |r| r.get(0))?;
            let all: i64 = c.query_row("SELECT COUNT(*) FROM page_uploads WHERE preview_id = ? AND at > ?", params![id, now - 3_600_000], |r| r.get(0))?;
            if n as usize >= per_hour || all as usize >= preview_per_hour {
                return Ok::<_, Error>(false);
            }
            c.execute("INSERT INTO page_uploads (preview_id, counted, at) VALUES (?, ?, ?)", params![id, counted, now])?;
            Ok(true)
        })
    }

    pub fn take_guest_slot(&self, id: &str, share: &str, per_hour: usize) -> Result<Option<String>> {
        let now = self.now_ms()?;
        let slot = format!("slot_{}", &new_token()[..12]);
        self.db.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM guest_notes WHERE preview_id = ? AND share_id = ? AND at > ?", params![id, share, now - 3_600_000], |r| r.get(0))?;
            if n as usize >= per_hour {
                return Ok::<_, Error>(None);
            }
            c.execute("INSERT INTO guest_notes (preview_id, share_id, review_id, at) VALUES (?, ?, ?, ?)", params![id, share, slot, now])?;
            Ok(Some(slot.clone()))
        })
    }

    /// The note was made: its slot names its review.
    pub fn fill_guest_slot(&self, id: &str, slot: &str, review: &str) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE guest_notes SET review_id = ? WHERE preview_id = ? AND review_id = ?", params![review, id, slot]).map(drop))?;
        Ok(())
    }

    /// The note wasn't made: its slot goes back.
    pub fn drop_guest_slot(&self, id: &str, slot: &str) -> Result<()> {
        self.db.write(|c| c.execute("DELETE FROM guest_notes WHERE preview_id = ? AND review_id = ?", params![id, slot]).map(drop))?;
        Ok(())
    }

    /// The reviews guests left through share link `share`.
    pub fn guest_note_ids(&self, id: &str, share: &str) -> Result<std::collections::HashSet<String>> {
        Ok(self.db.read(|c| c.query("SELECT review_id FROM guest_notes WHERE preview_id = ? AND share_id = ?", params![id, share], |r| r.get::<_, String>(0)))?.into_iter().collect())
    }

    /// A share link's maker was just asked about (and still may).
    pub fn share_maker_checked(&self, share: &str, now: i64) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE shares SET maker_checked = ? WHERE id = ?", params![now, share]).map(drop))?;
        Ok(())
    }

    /// When the share link `token` of preview `id` ends, if it's live (not revoked, not past).
    pub fn share_ends(&self, id: &str, token: &str) -> Result<Option<i64>> {
        let now = self.now_ms()?;
        Ok(self.db.read(|c| {
            c.query_row("SELECT expires_at FROM shares WHERE preview_id = ? AND hash = ? AND path IS NULL AND revoked = 0 AND expires_at > ?", params![id, bypass_hash(token), now], |r| r.get(0)).optional()
        })?)
    }

    // ── signed-in visitors (`access: team`, `visit.rs`) ──

    /// A one-use ticket for `user` (`handle`, signed in as roll session `roll_session`) into
    /// preview `id`, kept by its SHA-256. `false`, and nothing kept, unless the project has team
    /// access: read in the same write, so a change of access (which deletes tickets) can't miss it.
    /// `session_until`: when the session it was handed on from ends (another of the preview's
    /// hosts'), which the session it opens never outlasts; none for a ticket roll's dashboard gave.
    #[allow(clippy::too_many_arguments)]
    pub fn put_visit_ticket(&self, hash: &str, id: &str, project: &str, user: &str, handle: &str, roll_session: &str, expires_at: i64, session_until: Option<i64>) -> Result<bool> {
        self.db.write(|c| {
            if !team_access(c, project)? {
                return Ok(false);
            }
            c.execute(
                "INSERT INTO visit_tickets (hash, preview_id, project_id, user_id, handle, roll_session, expires_at, session_until) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![hash, id, project, user, handle, roll_session, expires_at, session_until],
            )?;
            Ok::<_, Error>(true)
        })
    }

    /// A ticket used: it goes either way (and every expired one with it), and if it was this
    /// preview's, still good, and its project still has team access, a session (`session`, by
    /// its SHA-256, until `expires_at`, or the end of the session its ticket was handed on from
    /// if that comes first) takes its place in the same write. The session's
    /// person, roll session and project. Who it is goes in the preview's activity (once per
    /// session: a session is opened once) and its visitors ([`Store::visitors`]).
    pub fn open_visit_session(&self, ticket: &str, session: &str, id: &str, expires_at: i64, now: i64) -> Result<Option<VisitSession>> {
        self.db.write(|c| {
            let row = c
                .query_row("SELECT preview_id, project_id, user_id, roll_session, expires_at, handle, session_until FROM visit_tickets WHERE hash = ?", [ticket], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<i64>>(6)?))
                })
                .optional()?;
            c.execute("DELETE FROM visit_tickets WHERE hash = ? OR expires_at < ?", params![ticket, now])?;
            let Some((_, project, user, roll_session, _, handle, session_until)) = row.filter(|(p, _, _, _, exp, _, _)| p == id && *exp >= now) else { return Ok(None) };
            let expires_at = session_until.map_or(expires_at, |until| until.min(expires_at));
            if !team_access(c, &project)? {
                return Ok(None);
            }
            c.execute("DELETE FROM visit_sessions WHERE expires_at < ?", [now])?;
            c.execute(
                "INSERT INTO visit_sessions (hash, preview_id, project_id, user_id, roll_session, expires_at, checked_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![session, id, project, user, roll_session, expires_at, now],
            )?;
            // A ticket from a node that predates handles has none: the handle kept stays.
            let who = if handle.is_empty() { user.as_str() } else { handle.as_str() };
            let last: Option<i64> = c.query_row("SELECT last_at FROM visits WHERE preview_id = ? AND user_id = ?", [id, user.as_str()], |r| r.get(0)).optional()?;
            c.execute(
                "INSERT INTO visits (preview_id, user_id, handle, first_at, last_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (preview_id, user_id) DO UPDATE SET handle = CASE WHEN ? = '' THEN visits.handle ELSE excluded.handle END, last_at = excluded.last_at",
                params![id, user, who, now, now, handle],
            )?;
            // In the activity once a day per person: a new device or an ended session isn't news,
            // and the log keeps the last ACTIVITY_KEEP lines.
            if last.is_none_or(|t| now - t >= 86_400_000) {
                append(c, id, now, &format!("{who} opened it (signed in to roll)"))?;
            }
            Ok::<_, Error>(Some(VisitSession { user, roll_session, project, expires_at, checked_at: now }))
        })
    }

    /// A session in preview `id`: its person, project, when it ends and when its person was last
    /// asked about.
    pub fn visit_session(&self, hash: &str, id: &str) -> Result<Option<VisitSession>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT user_id, roll_session, project_id, expires_at, checked_at FROM visit_sessions WHERE hash = ? AND preview_id = ?", [hash, id], |r| {
                Ok(VisitSession { user: r.get(0)?, roll_session: r.get(1)?, project: r.get(2)?, expires_at: r.get(3)?, checked_at: r.get(4)? })
            })
            .optional()
        })?)
    }

    /// Its person (`user`, in preview `id`) may still open the project, as of `now`: also when
    /// they were last in it ([`Store::visitors`]), so that's as fresh as the recheck.
    pub fn visit_checked(&self, hash: &str, id: &str, user: &str, now: i64) -> Result<()> {
        self.db.write(|c| {
            c.execute("UPDATE visit_sessions SET checked_at = ? WHERE hash = ?", params![now, hash])?;
            c.execute("UPDATE visits SET last_at = ? WHERE preview_id = ? AND user_id = ? AND last_at < ?", params![now, id, user, now])?;
            Ok::<_, Error>(())
        })
    }

    /// Who signed in to preview `id` (`access: team`), the last [`VISITORS`] by when they were
    /// last in it (as of a session's recheck), latest first.
    pub fn visitors(&self, id: &str) -> Result<Vec<crate::Visitor>> {
        Ok(self.db.read(|c| {
            c.query(&format!("SELECT handle, last_at FROM visits WHERE preview_id = ? ORDER BY last_at DESC, handle LIMIT {VISITORS}"), [id], |r| Ok(crate::Visitor { who: r.get(0)?, last_at: r.get(1)? }))
        })?)
    }

    /// Share link `token` of preview `id` was followed on `day` (days since 1970): a line in the
    /// preview's activity, once per link per day. Whether this was the day's first.
    /// A read first: a client that keeps no cookie follows the link on every request, and only the
    /// day's first is a write.
    pub fn share_opened(&self, id: &str, token: &str, day: i64, now: i64) -> Result<bool> {
        let hash = bypass_hash(token);
        let seen: Option<Option<i64>> = self.db.read(|c| c.query_row("SELECT opened_day FROM shares WHERE preview_id = ? AND hash = ?", params![id, hash], |r| r.get(0)).optional())?;
        if seen.flatten().is_some_and(|d| d >= day) {
            return Ok(false);
        }
        self.db.write(|c| {
            let first = c.execute("UPDATE shares SET opened_day = ? WHERE preview_id = ? AND hash = ? AND (opened_day IS NULL OR opened_day < ?)", params![day, id, bypass_hash(token), day])? > 0;
            if first {
                append(c, id, now, "a share link opened it")?;
            }
            Ok::<_, Error>(first)
        })
    }

    pub fn end_visit_session(&self, hash: &str) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM visit_sessions WHERE hash = ?", [hash])?;
            Ok::<_, Error>(())
        })
    }

    /// The earlier pushes a preview keeps reachable, newest first.
    pub fn pinned(&self, id: &str) -> Result<Vec<crate::Pinned>> {
        Ok(self.db.read(|c| {
            c.query("SELECT service, revision, url, at FROM pinned WHERE preview_id = ? ORDER BY at DESC", [id], |r| {
                Ok(crate::Pinned { service: r.get(0)?, revision: r.get(1)?, url: r.get(2)?, share_url: None, at: r.get(3)?, own_data: Vec::new() })
            })
        })?)
    }

    // ── views ──

    /// The preview as the API shows it.
    pub fn preview(&self, id: &str) -> Result<Preview> {
        let r = self.row(id)?;
        self.view(r)
    }

    /// What a preview costs (asleep a month, active an hour, this month so far), without the rest
    /// of its view: what the budget adds up each pass.
    pub fn cost(&self, r: &Row) -> Result<Cost> {
        self.cost_of(r, &self.resources(&r.id)?, &self.services_with_time(&r.id)?)
    }

    fn cost_of(&self, r: &Row, resources: &[ResourceRow], services: &[(Service, i64)]) -> Result<Cost> {
        let mut cost = Cost::default();
        let now = self.now_ms()?;
        let month_start = month_start(now);
        let held_hours = (now - r.created_at.max(month_start)).max(0) as f64 / HOUR_MS;
        for res in resources {
            cost.bytes += res.bytes;
            cost.sleeping_usd_month += res.usd_month;
            cost.active_usd_hour += res.usd_hour;
            // Storage since the start of the month at today's size, plus what the product
            // metered for compute.
            cost.month_to_date_usd += res.usd_month * held_hours / MONTH_HOURS + res.spent_usd;
        }
        // Earlier pushes' copies of the data: kept like the branches (storage only; their compute
        // runs as the preview's does, when someone opens one).
        for (bytes, usd_month, spent) in self.pinned_usage(&r.id)? {
            cost.bytes += bytes;
            cost.sleeping_usd_month += usd_month;
            cost.month_to_date_usd += usd_month * held_hours / MONTH_HOURS + spent;
        }
        for (s, active_ms) in services {
            let gib = s.memory_mb as f64 / 1024.0;
            cost.active_usd_hour += gib * self.rates.usd_per_container_gib_hour;
            cost.month_to_date_usd += gib * self.rates.usd_per_container_gib_hour * (*active_ms as f64 / HOUR_MS);
        }
        // Its browsers' and jobs' containers, at the same rate (`max_usd_month` caps them too).
        cost.runs_usd = self.run_usage_month(&r.id)? as f64 / HOUR_MS * self.rates.usd_per_container_gib_hour;
        cost.month_to_date_usd += cost.runs_usd;
        // Its roll apps services, as roll apps billed their `pv-` environments (builds included):
        // roll's runtime never ran them, so they have no running time here.
        cost.month_to_date_usd += self.service_spend_month(&r.id)?;
        Ok(cost)
    }

    pub fn view(&self, r: Row) -> Result<Preview> {
        let (settings, unread) = match self.settings(&r.project_id) {
            Err(Error::RulesUnread { .. }) => (self.settings_to_show(&r.project_id)?, true),
            read => (read?, false),
        };
        let resources = self.resources(&r.id)?;
        let services = self.services_with_time(&r.id)?;
        let cost = self.cost_of(&r, &resources, &services)?;
        // With link access, the links roll hands out carry the token (once; then a cookie). With
        // team access they're plain: people sign in instead.
        let token = match self.access(&r.id) {
            Err(Error::RulesUnread { .. }) => None,
            read => read?.and_then(|a| a.link_token().map(str::to_string)),
        };
        let share = |u: &str| match &token {
            Some(t) => format!("{}/?roll_access={t}", u.trim_end_matches('/')),
            None => u.to_string(),
        };
        // The first web service's (web services come first): a worker has none.
        let url = services.first().filter(|(s, _)| !s.worker).map(|(s, _)| s.url.clone());
        let share_url = url.as_deref().map(share);
        // The page the change is about, on the first service: where Open lands.
        let page = self.page(&r.id)?.0;
        let open_url = url.as_deref().zip(page.as_deref()).map(|(u, page)| crate::page::shared(u, page, token.as_deref()));
        let (schema_changes, schema_risks, release) = self.release_facts(&r.id)?;
        // Only at the head it's for: one asked at an earlier head never runs, and an earlier
        // head's outcome isn't this one's.
        let rehearsal = self.runtime_fact::<crate::Rehearsal>(&r.id, "rehearsal")?.filter(|x| x.head == r.build());
        let main_on_change = self.runtime_fact::<crate::MainOnChange>(&r.id, "main_on_change")?.filter(|x| x.head == r.build());
        let replay = self.runtime_fact::<crate::Replay>(&r.id, "replay")?.filter(|x| x.head == r.build());
        let masks_kept: Vec<crate::MaskKept> = self.runtime_fact(&r.id, "masks_kept")?.unwrap_or_default();
        let masked_by_default: Vec<crate::MaskedByDefault> = self.runtime_fact(&r.id, "masked_by_default")?.unwrap_or_default();
        let schema_overlaps = self.schema_overlaps(&r, schema_changes.as_deref())?;
        let kept_until = self.kept_until(&r.id)?;
        // Its page as a link only when it's `https://` (it's kept whole to tell its repository).
        let pull = self.git_pull(&r.id)?.map(|mut g| {
            if !g.url.starts_with("https://") {
                g.url.clear();
            }
            g
        });
        let goes_at = self.goes_at(&r.id)?;
        let reported_by = self.reported_by(&r.id)?;
        // The screenshot row in one read, without its images.
        let f = self.shot_facts(&r.id)?;
        let screenshot_at = f.at;
        let phone_percent = f.phone_change_bp.map(|bp| bp as f64 / 100.0);
        let visual_change = f.prev_head.clone().zip(f.change_bp).map(|(since, bp)| crate::VisualChange { since, percent: bp as f64 / 100.0, phone_percent });
        let phone_screenshot = f.has_phone;
        // The page the change is about leads the other pages, in the lists and in the review.
        let mut pages = self.page_checks(&r.id)?;
        if let Some(page) = &page {
            let first = services.first().map(|(s, _)| s.name.as_str());
            pages.sort_by_key(|p| !crate::page::is(&p.path, page, first));
        }
        let baseline = r.is_baseline();
        let (page_a11y, page_health, page_links) = (f.a11y, f.health, f.links);
        let base_row = f.base;
        let base_differs = base_row.as_ref().is_some_and(|b| b.change_bp > 0);
        let base_change = base_row.map(|b| crate::BaseChange {
            branch: b.branch,
            percent: b.change_bp as f64 / 100.0,
            phone_percent: b.phone_bp.map(|p| p as f64 / 100.0),
            head: b.head,
            load_ms: b.speed.as_ref().map(|s| s.load_ms),
            lcp_ms: b.speed.as_ref().and_then(|s| s.lcp_ms),
            a11y_added: page_a11y.as_ref().zip(b.a11y.as_ref()).map(|(ours, main)| ours.added_since(main)),
            errors_added: page_health.as_ref().zip(b.health.as_ref()).map(|(ours, main)| ours.added_since(main)),
            text: b.text,
            seo_added: page_a11y.as_ref().and_then(|a| a.seo.as_ref()).zip(b.a11y.as_ref().and_then(|a| a.seo.as_ref())).map(|(ours, main)| ours.added_since(main)),
            links_added: page_links.as_ref().zip(b.links.as_ref()).map(|(ours, main)| ours.added_since(main)),
            api: b.api,
            api_breaking: b.api_breaking,
            api_unread: b.api_unread,
            endpoints: f.speed.as_ref().map(|now| {
                let main = b.speed.as_ref().map(|s| s.endpoints.as_slice()).unwrap_or_default();
                now.endpoints
                    .iter()
                    .map(|e| {
                        let m = main.iter().find(|m| m.path == e.path);
                        let ok = |s: u16| (200..300).contains(&s);
                        let shape_changes = m.filter(|m| ok(m.status) && ok(e.status)).map(|m| crate::shape_changes(&e.shape, &m.shape)).unwrap_or_default();
                        crate::EndpointAgainst { path: e.path.clone(), ms: e.ms, status: e.status, main_ms: m.map(|m| m.ms), shape_changes }
                    })
                    .collect()
            }).unwrap_or_default(),
        });
        let first_unstable = page_health.as_ref().is_some_and(|h| h.unstable);
        // What the run at the screenshot's head left out of what the change touched.
        let untaken = self.runtime_fact::<crate::SkippedAt>(&r.id, "skipped")?.filter(|s| f.head.as_deref() == Some(s.head.as_str())).map_or(0, |s| s.skipped.touched_stories);
        let visual_review = self.visual_review(&r, settings.visual_review, settings.checks.visual_threshold, base_change.as_ref(), &pages, first_unstable, f.head, untaken)?;
        let sign_off = self.sign_off_view(&r, settings.sign_off, &settings.sign_off_people)?;
        let page_speed = f.speed.map(|now| crate::PageSpeedView { now: now.without_shapes(), before: f.prev_speed.map(crate::PageSpeed::without_shapes) });
        // What the holder read against main's, for this head only (a push reads it again), and
        // whether it compared at this head at all (errors; routes too with traces).
        let new_errors = self.runtime_fact::<crate::NewErrors>(&r.id, "new_errors")?.filter(|f| f.head == r.head);
        let served_secrets = self.runtime_fact::<crate::ServedSecrets>(&r.id, "served_secrets")?.filter(|f| f.head == r.build()).map(|f| f.secrets).unwrap_or_default();
        let no_services = self.runtime_fact::<crate::NoServices>(&r.id, "no_services")?.filter(|f| f.head == r.head);
        let skipped = self.runtime_fact::<crate::SkippedAt>(&r.id, "skipped")?.filter(|f| f.head == r.build() && !f.skipped.is_empty()).map(|f| f.skipped);
        let slower_routes = if settings.traces { self.runtime_fact::<crate::SlowerRoutes>(&r.id, "slower_routes")?.filter(|f| f.head == r.head) } else { None };
        let base_branch = if r.change_id.is_some() { self.runtime_fact::<String>(&r.id, crate::BASE_BRANCH)? } else { None };
        let with: Vec<crate::With> = self.runtime_fact(&r.id, crate::WITH)?.unwrap_or_default();
        let compared_at = |kind: &str| -> Result<bool> { Ok(self.runtime_fact::<String>(&r.id, kind)?.as_deref() == Some(r.head.as_str())) };
        let regressions_compared = compared_at("compared_errors")? && (!settings.traces || compared_at("compared_routes")?);
        // Its own proxy's record (with the keys it holds), and roll apps' counts for its services there.
        let closed = settings.egress_for(r.trusted) == crate::settings::EgressRule::Roll;
        let on_apps = self.runtime_fact::<crate::AppsIntercepted>(&r.id, "intercepted_apps")?.filter(|_| closed);
        let timeline = self.runtime_fact::<crate::Timeline>(&r.id, "timeline")?.filter(|t| t.head == r.head);
        let browser_checks = self.runtime_fact::<crate::BrowserChecks>(&r.id, "browser_checks")?.filter(|b| b.head == r.head);
        let browser_checks_read = browser_checks.is_some();
        let browser_checks = browser_checks.map(|b| b.checks).unwrap_or_default();
        let intercepted = match (self.runtime_fact::<crate::Intercepted>(&r.id, "intercepted")?.filter(|x| !x.keys.is_empty()), on_apps) {
            (Some(x), on_apps) => Some(crate::Intercepted { on_apps, ..x }),
            (None, Some(a)) => Some(crate::Intercepted { on_apps: Some(a), ..Default::default() }),
            (None, None) => None,
        };
        let regressions = match settings.regressions {
            crate::settings::RegressionsRule::Off => None,
            crate::settings::RegressionsRule::Check => Some("check".to_string()),
            crate::settings::RegressionsRule::Required => Some("required".to_string()),
        };
        // Only where there's a Postgres branch to rehearse on: a rule that could never be met
        // holds nothing back.
        let rehearsable = self.resources(&r.id)?.iter().any(|x| x.kind == crate::Kind::Postgres && x.r#ref.is_some());
        let release_checks = match settings.release_checks {
            _ if !rehearsable => None,
            crate::settings::ReleaseChecksRule::Off => None,
            crate::settings::ReleaseChecksRule::Check => Some("check".to_string()),
            crate::settings::ReleaseChecksRule::Required => Some("required".to_string()),
        };
        // An acceptance counts at its head, for what it accepted (more at that head asks again), and
        // for a required rule (or while the rules can't be read) only a person's.
        let showing = crate::RegressionsAccepted::of(slower_routes.as_ref(), new_errors.as_ref());
        let errors_total = new_errors.as_ref().map_or(0, |n| n.total);
        let regressions_accepted = self
            .runtime_fact::<crate::RegressionsAccepted>(&r.id, "regressions_accepted")?
            .filter(|a| a.head == r.head && errors_total <= a.errors_total && showing.iter().all(|w| a.what.contains(w)))
            .filter(|a| a.person || (!unread && settings.regressions != crate::settings::RegressionsRule::Required));
        let screenshot_link = screenshot_at.map(|at| self.link_at(&r.id, at, None)).transpose()?;
        let diff_link = match screenshot_at.filter(|_| base_differs) {
            Some(at) => Some(self.link_at(&r.id, at, Some("diff=base"))?),
            None => None,
        };
        let copies = self.pinned_data(&r.id)?;
        let held = self.pinned_usage(&r.id)?;
        let copies_total = crate::Copies { count: held.len(), bytes: held.iter().map(|x| x.0).sum(), usd_month: (held.iter().map(|x| x.1).sum::<f64>() * 10_000.0).round() / 10_000.0 };
        let earlier = self.pinned(&r.id)?.into_iter().map(|mut p| {
            p.share_url = Some(share(&p.url));
            p.own_data = copies.iter().filter(|d| d.revision == p.revision).map(|d| d.kind).collect();
            p.own_data.sort();
            p.own_data.dedup();
            p
        });
        let earlier = earlier.collect();
        // A roll apps build's (`apps:` host) is roll apps' to keep; one of a service the preview
        // no longer runs has nothing to start in.
        let gone = self
            .gone_pushes(&r.id)?
            .into_iter()
            .map(|(host, service, revision, at)| {
                let startable = r.trusted && r.desired != Desired::Deleted && !host.starts_with("apps:") && services.iter().any(|(s, _)| s.name == service);
                crate::Gone { service, revision, at, startable }
            })
            .collect();
        let next_at = retry_at(&r);
        Ok(Preview {
            id: r.id,
            project: r.project_id,
            slug: r.slug,
            repo: r.repo,
            change: r.change_id,
            number: r.number,
            github_pr: r.github_pr,
            branch: r.branch,
            title: r.title,
            runs: r.runs,
            head: r.head,
            reaches: settings.egress_for(r.trusted),
            trusted: r.trusted,
            outside: !r.trusted,
            desired: r.desired,
            next_at,
            attempts: r.attempts,
            state: r.state,
            error: r.error,
            url,
            share_url,
            page,
            open_url,
            services: services
                .into_iter()
                .map(|(mut s, _)| {
                    s.share_url = (!s.worker).then(|| share(&s.url));
                    s
                })
                .collect(),
            resources: resources
                .into_iter()
                .map(|x| {
                    // What's masked: the rules but `keep`, and what was masked by default (no
                    // rules needed). Until the branch is masked that isn't known: a branch that
                    // will be is said masked (nothing serves it meanwhile).
                    let key = format!("{}:{}", x.kind.as_str(), x.parent);
                    let rules = settings.masking.get(&key).map_or(0, |m| m.values().filter(|r| r.trim() != crate::mask::KEEP).count());
                    let by_default = masked_by_default.iter().filter(|m| m.resource == key).count();
                    let unknown = x.state != crate::ResourceState::Ready && settings.masks(x.kind, &x.parent, x.mode);
                    let masks = rules + by_default + usize::from(unknown);
                    Resource { data: crate::Data::of(x.kind, x.mode, masks), kind: x.kind, parent: x.parent, r#ref: x.r#ref, mode: x.mode, state: x.state, error: x.error, bytes: x.bytes }
                })
                .collect(),
            cost: cost.rounded(),
            schema_risks,
            schema_changes,
            schema_overlaps,
            rehearsal,
            main_on_change,
            replay,
            masks_kept,
            masked_by_default,
            release,
            kept_until,
            pull,
            goes_at,
            reported_by,
            earlier,
            gone,
            browser_checks,
            browser_checks_read,
            browser_checks_rule: match settings.browser_checks {
                crate::settings::BrowserChecksRule::Report => None,
                crate::settings::BrowserChecksRule::Check => Some("check".into()),
                crate::settings::BrowserChecksRule::Required => Some("required".into()),
            },
            copies: copies_total,
            screenshot_at,
            visual_change,
            phone_screenshot,
            base_change,
            pages,
            visual_review,
            sign_off,
            page_links,
            slower_routes,
            new_errors,
            served_secrets,
            no_services,
            skipped,
            regressions,
            release_checks,
            regressions_accepted,
            regressions_compared,
            base_branch,
            with,
            intercepted,
            notes: None,
            waiting: None,
            timeline,
            page_speed,
            page_health,
            page_a11y,
            screenshot_link,
            diff_link,
            note_links: Vec::new(),
            open_notes: None,
            last_reset_at: r.last_reset_at,
            last_active_at: r.last_active_at,
            expires_at: r.expires_at,
            baseline,
            created_by: r.created_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

/// `project`'s stored rules, still sealed, or why they can't be read.
fn parse_rules(project: &str, json: &str) -> Result<Settings> {
    Settings::parse(json).ok_or_else(|| Error::RulesUnread { project: project.into(), why: "a newer version of roll wrote them, or what's stored is damaged".into() })
}

/// Whether `project`'s previews let people in by signing in (`access: team`), inside a write.
fn team_access(c: &code_sql::Conn<'_>, project: &str) -> Result<bool> {
    let json: Option<String> = c.query_row("SELECT json FROM settings WHERE project_id = ?", [project], |r| r.get(0)).optional()?;
    Ok(json.and_then(|j| Settings::parse(&j)).is_some_and(|s| s.access == crate::settings::Access::Team))
}

/// A preview's access token: 24 random characters of lowercase base32 (120 bits).
pub(crate) fn new_token() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = [0u8; 24];
    roll_crypto::random(&mut b);
    b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect()
}

fn slug_taken(c: &Conn<'_>, slug: &str) -> code_sql::Result<bool> {
    Ok(c.query_row("SELECT 1 FROM previews WHERE slug = ?", [slug], |_| Ok(())).optional()?.is_some())
}

fn host_taken(c: &Conn<'_>, host: &str) -> code_sql::Result<bool> {
    Ok(c.query_row("SELECT 1 FROM services WHERE host = ? UNION ALL SELECT 1 FROM pinned WHERE host = ? LIMIT 1", [host, host], |_| Ok(())).optional()?.is_some())
}

/// How much a preview's page differs from its project's preview of the default branch.
#[derive(Clone, Debug, PartialEq)]
pub struct BaseRow {
    /// The default branch's preview.
    pub preview: String,
    pub branch: String,
    /// The head of it compared with (`None`: compared before roll kept it).
    pub head: Option<String>,
    /// How its first page loaded there, and what it missed (to say what the change added).
    pub speed: Option<crate::PageSpeed>,
    pub a11y: Option<crate::PageA11y>,
    pub health: Option<crate::PageHealth>,
    pub change_bp: i64,
    pub phone_bp: Option<i64>,
    /// The first page's words against its (`visual::text_diff`).
    pub text: Option<crate::TextDiff>,
    /// Its first page's broken links there.
    pub links: Option<crate::PageLinks>,
    /// Its API's operations against the change's (`visual::text_diff`).
    pub api: Option<crate::TextDiff>,
    /// What the change breaks inside the operations both keep.
    pub api_breaking: Vec<String>,
    /// Main's API document was read and the change's wasn't.
    pub api_unread: bool,
}

/// Live share links a preview may have at once.
pub const SHARES_MAX: usize = 20;
/// The most live webhook URLs a preview has.
pub const WEBHOOKS_MAX: usize = 20;
/// The most snapshots the team's tests keep on a preview.
pub const SNAPSHOTS_MAX: usize = 40;

/// [`Store::claim_note_work`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub enum NoteWorkClaim {
    Mine,
    Made(u64, String),
    Busy,
}

/// Earlier pushes kept reachable per service.
/// How long after it was replaced an earlier push still answers requests that name it (skew
/// protection), as roll apps' window.
pub const SKEW_WINDOW_MS: i64 = 24 * 3600 * 1000;
pub const PINNED_KEEP: usize = 3;

/// An earlier push its preview no longer keeps ([`Store::gone_push`]): whose it was, and the
/// service's current URL (none once the preview no longer runs it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GonePush {
    pub preview: String,
    pub service: String,
    pub revision: String,
    pub current_url: Option<String>,
}
/// How many of a preview's evicted pushes still say they're gone.
pub const GONE_KEPT: usize = 30;

/// How long who pushed a branch is kept ([`Store::note_pushes`]).
const PUSHERS_KEEP_MS: i64 = 90 * 24 * 3_600_000;
/// How long an event is kept for followers (`GET /v1/previews/events`).
const EVENTS_KEEP_MS: i64 = 7 * 24 * 3_600_000;
/// How often a waiting follower reads the events again for another node's (its own node's wake
/// it at once).
const EVENTS_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest a follower waits for an event (`wait`).
pub const EVENTS_WAIT_MAX_S: u64 = 25;

/// Record an event in the write that made it so. Its `seq` is taken inside that write (never a
/// sequence, whose values are handed out outside it), so on Postgres two writers conflict and one
/// re-runs: commit order is seq order, and a follower past one never misses an earlier one.
fn emit(c: &Conn<'_>, at: i64, kind: &str, project: &str, preview: &str, change: Option<&str>, data: &serde_json::Value) -> code_sql::Result<()> {
    let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM events", (), |r| r.get(0))?;
    c.execute(
        "INSERT INTO events (seq, at, kind, project_id, preview_id, change_id, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![seq, at, kind, project, preview, change, data.to_string()],
    )?;
    c.execute("DELETE FROM events WHERE at < ?", [at - EVENTS_KEEP_MS])?;
    Ok(())
}

fn append(c: &Conn<'_>, id: &str, at: i64, message: &str) -> code_sql::Result<()> {
    let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM activity WHERE preview_id = ?", [id], |r| r.get(0))?;
    let message: String = message.chars().take(2000).collect();
    c.execute("INSERT INTO activity (preview_id, seq, at, message) VALUES (?, ?, ?, ?)", params![id, seq, at, message])?;
    c.execute("DELETE FROM activity WHERE preview_id = ? AND seq <= ?", params![id, seq - ACTIVITY_KEEP])?;
    Ok(())
}

/// A spent budget holding a project's previews asleep (`budget_sleeps`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BudgetSleep {
    /// The month it's of (its first millisecond): a new month ends it.
    pub month: i64,
    /// The budget that was spent.
    pub max_usd: f64,
    /// When it began: with `month`, which hold this is (one begun again after a raise is another).
    pub at: i64,
    /// Whether the project's owners and admins were told this month.
    pub told: bool,
}

/// The first millisecond of `now`'s month (UTC).
pub fn month_start(now_ms: i64) -> i64 {
    let days = now_ms.div_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    (days - (d - 1)) * 86_400_000
}

/// Whether `what`'s mail is off in a person's kept settings (`mail`: about notes; `preview`: about
/// failed previews).
fn off_already(what: crate::notes::Unsubscribe, mail: &str, preview: bool) -> bool {
    match what {
        crate::notes::Unsubscribe::Notes => mail == crate::notes::NoteMail::Off.as_str(),
        crate::notes::Unsubscribe::Failed => !preview,
    }
}

#[cfg(test)]
impl Store {
    /// What the database keeps, for tests that look for a value at rest: SQLite's `file` and its
    /// WAL (free pages too), or on Postgres (`ROLL_CODE_TEST_DATABASE`) every row of every table.
    pub(crate) fn at_rest(&self, file: &std::path::Path) -> String {
        if self.db.backend() == code_sql::Backend::Sqlite {
            let wal = std::path::PathBuf::from(format!("{}-wal", file.display()));
            return [file, &wal].iter().map(|f| String::from_utf8_lossy(&std::fs::read(f).unwrap_or_default()).into_owned()).collect();
        }
        self.db
            .read(|c| {
                let mut rows = Vec::new();
                for table in c.query("SELECT tablename FROM pg_tables WHERE schemaname = current_schema()", (), |r| r.get::<_, String>(0))? {
                    rows.extend(c.query(&format!("SELECT CAST(t AS TEXT) FROM \"{table}\" t"), (), |r| r.get::<_, String>(0))?);
                }
                Ok::<_, code_sql::Error>(rows.join("\n"))
            })
            .unwrap()
    }
}

/// A failed preview's next try on the backoff: none while it's being tried (its `next_at` is
/// then the converge's lease, set 5 minutes on when it was last written, which no backoff step
/// is: 15 s × 2ⁿ is 240 s, then 480 s), none once it's asked for now (0) or settled.
fn retry_at(r: &Row) -> Option<i64> {
    let ahead = r.next_at - r.updated_at;
    let leased = (crate::engine::CONVERGE_LEASE_MS - 5_000..=crate::engine::CONVERGE_LEASE_MS).contains(&ahead);
    (r.state == State::Failed && r.attempts > 0 && r.next_at > 0 && r.next_at < crate::engine::SETTLED && !leased).then_some(r.next_at)
}

/// `text`'s end within [`KEPT_OUTPUT_BYTES`], from a line's start, and whether its start was cut.
pub(crate) fn output_end(text: &str) -> (&str, bool) {
    if text.len() <= KEPT_OUTPUT_BYTES {
        return (text, false);
    }
    let mut from = text.len() - KEPT_OUTPUT_BYTES;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let rest = &text[from..];
    (rest.split_once('\n').map_or(rest, |(_, after)| after), true)
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_share_link_opens_its_preview_until_it_ends_or_is_revoked() {
        let (_dir, store) = store();
        let (row, _) = store.create(&new("chg_share")).unwrap();
        let id = row.id.as_str();
        let now = store.now_ms().unwrap();
        let (share, token) = store.create_share(id, now + 3_600_000, "ada", None, "", false).unwrap();
        assert!(token.starts_with("rps_") && share.id.starts_with("shr_"));
        assert_eq!(store.share_ends(id, &token).unwrap(), Some(now + 3_600_000));
        assert_eq!(store.share_ends("pv_other", &token).unwrap(), None, "another preview");
        assert_eq!(store.share_ends(id, "rps_guess").unwrap(), None);
        let (_, ended) = store.create_share(id, now - 1, "ada", None, "", false).unwrap();
        assert_eq!(store.share_ends(id, &ended).unwrap(), None, "past its end");
        store.revoke_share(id, &share.id).unwrap();
        assert_eq!(store.share_ends(id, &token).unwrap(), None, "revoked");
        // Only its hash is kept: the list never has a token.
        let listed = serde_json::to_string(&store.shares(id).unwrap()).unwrap();
        assert!(!listed.contains(&token) && listed.contains("\"revoked\":true"));
    }

    #[test]
    fn a_screenshot_link_is_signed_and_expires() {
        let (_dir, store) = store();
        store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Public, ..Default::default() }).unwrap();
        let (row, _) = store.create(&new("chg_shot")).unwrap();
        let id = row.id.as_str();
        assert_eq!(store.screenshot_link(id).unwrap(), None, "no screenshot, no link");
        store.set_screenshot(id, "cs_1", b"\x89PNG...", None, None).unwrap();
        let (exp, sig) = store.screenshot_link(id).unwrap().unwrap();
        assert!(store.screenshot_link_ok(id, exp, &sig, None).unwrap());
        assert!(!store.screenshot_link_ok("pv_other", exp, &sig, None).unwrap(), "another preview");
        assert!(!store.screenshot_link_ok(id, exp + 1, &sig, None).unwrap(), "a moved expiry");
        assert!(!store.screenshot_link_ok(id, exp, &"0".repeat(64), None).unwrap(), "a guess");
        // The diff's link is its own: neither opens the other.
        let (_, diff) = store.diff_link(id).unwrap().unwrap();
        assert!(store.screenshot_link_ok(id, exp, &diff, Some("diff=base")).unwrap());
        assert!(!store.screenshot_link_ok(id, exp, &diff, None).unwrap() && !store.screenshot_link_ok(id, exp, &sig, Some("diff=base")).unwrap());
        let past = store.now_ms().unwrap() - 1;
        let stale = hex::encode({
            use roll_crypto::hmac::Mac;
            store.link_mac(id, past, None).unwrap().finalize().into_bytes()
        });
        assert!(!store.screenshot_link_ok(id, past, &stale, None).unwrap(), "expired");
        // A failed try keeps the screenshot (and its link); a private preview's link is dead.
        store.set_screenshot_tried(id, "cs_2").unwrap();
        assert!(store.screenshot_link_ok(id, exp, &sig, None).unwrap(), "a failed try keeps the last one");
        store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Link, ..Default::default() }).unwrap();
        assert!(!store.screenshot_link_ok(id, exp, &sig, None).unwrap(), "gone private");
    }

    use super::*;

    /// What previews keeps that's a credential is sealed at rest with the deployment key, bound to
    /// its row: a preview's own variables, the rules' pasted values (a reference stays as it is)
    /// and the screenshot links' key. A database from before, in the clear, is sealed when the key
    /// comes, and nothing of it stays readable in the file or its `-wal`; with no key, a pasted
    /// value is refused, never written in the clear.
    #[test]
    fn credentials_are_sealed_at_rest_and_nothing_stays_in_the_file() {
        struct Hex;
        impl crate::ports::Sealer for Hex {
            fn seal(&self, aad: &str, plain: &str) -> String {
                format!("v1:{}|{}", hex::encode(aad), hex::encode(plain))
            }
            fn open(&self, aad: &str, sealed: &str) -> Option<String> {
                String::from_utf8(hex::decode(sealed.strip_prefix(&format!("v1:{}|", hex::encode(aad)))?).ok()?).ok()
            }
        }
        let (dir, store) = store();
        let (a, _) = store.create(&new("chg_va")).unwrap();
        let (b, _) = store.create(&new("chg_vb")).unwrap();
        // No key: a pasted value is refused (a reference isn't one).
        let refused = store.update_vars(&a.id, |v| {
            v.insert("STRIPE_KEY".into(), "sk_test_51Hx9".into());
            Ok(())
        });
        assert!(matches!(refused, Err(Error::BadRequest(_))));
        let mut rules = Settings::default();
        rules.env.insert("TOKEN".into(), "tok_rules_77".into());
        assert!(matches!(store.put_settings("prj_1", &rules), Err(Error::BadRequest(_))));
        rules.env.insert("TOKEN".into(), "roll://staging/TOKEN".into());
        store.put_settings("prj_1", &rules).unwrap();
        // An upgraded database: what an older version wrote in the clear, a replay's sign-in's
        // body with a pasted password among it.
        let mut old = Settings::default();
        old.env.insert("TOKEN".into(), "tok_rules_77".into());
        let mut old = serde_json::to_value(&old).unwrap();
        old["replay_login"] = serde_json::json!({ "path": "/login", "body": { "user": "$QA_USER", "password": "pw_login_88" } });
        store
            .db
            .write(|c| {
                c.execute("UPDATE settings SET json = ? WHERE project_id = 'prj_1'", [old.to_string()])?;
                c.execute("UPDATE previews SET vars = ? WHERE id = ?", params![r#"{"STRIPE_KEY":"sk_test_51Hx9"}"#, a.id])?;
                // A stream branch's SASL secret, as its product handed it out once.
                c.execute(
                    "INSERT INTO resources (preview_id, kind, parent, mode, ref, state, error, bytes, usd_month, usd_hour, spent_usd, kept, updated_at) VALUES (?, ?, 'st_1', 'branch', 'st_b', 'ready', NULL, 0, 0, 0, 0, 'sasl_secret_42', 0)",
                    params![a.id, Kind::Stream.as_str()],
                )?;
                c.execute("INSERT INTO keys (name, value) VALUES ('screenshots', ?) ON CONFLICT (name) DO UPDATE SET value = excluded.value", ["5c4e7f00aa11bb22"])
            })
            .unwrap();
        // Long since in the database file itself, not only its WAL.
        store.db.write_erasing(|_| Ok::<_, code_sql::Error>(())).unwrap();
        let file = dir.path().join("p.db");
        assert!(store.at_rest(&file).contains("sk_test_51Hx9"), "the premise: it's in the file");
        store.set_sealer(std::sync::Arc::new(Hex)).unwrap();
        // Read back as written, through the key.
        assert_eq!(store.vars(&a.id).unwrap()["STRIPE_KEY"], "sk_test_51Hx9");
        assert_eq!(store.settings("prj_1").unwrap().env["TOKEN"], "tok_rules_77");
        // The sign-in's body opens for a replay.
        let login = store.settings("prj_1").unwrap().replay_login.unwrap();
        let sent: serde_json::Value = serde_json::from_slice(&login.body_with(|_| Some("qa".into()), |_| None).unwrap().0).unwrap();
        assert_eq!(sent, serde_json::json!({ "user": "qa", "password": "pw_login_88" }));
        assert_eq!(store.resources(&a.id).unwrap()[0].kept.as_deref(), Some("sasl_secret_42"));
        // And what a product hands out from now on.
        store.set_resource(&a.id, Kind::Stream, "st_1", |r| r.kept = Some("sasl_secret_43".into())).unwrap();
        assert_eq!(store.resources(&a.id).unwrap()[0].kept.as_deref(), Some("sasl_secret_43"));
        // Nothing of it in the file, its free pages or its WAL (on Postgres: in no row).
        let kept = store.at_rest(&file);
        for v in ["sk_test_51Hx9", "tok_rules_77", "pw_login_88", "5c4e7f00aa11bb22", "sasl_secret_42", "sasl_secret_43"] {
            assert!(!kept.contains(v), "{v} at rest");
        }
        // Bound to its row: copied onto another preview, it doesn't open.
        let sealed: String = store.db.read(|c| c.query_row("SELECT vars FROM previews WHERE id = ?", [a.id.as_str()], |r| r.get(0))).unwrap();
        store.db.write(|c| c.execute("UPDATE previews SET vars = ? WHERE id = ?", params![sealed, b.id]).map(drop)).unwrap();
        assert!(store.vars(&b.id).is_err());
    }

    /// Sessions kept without a note hold their caps: at most `SESSIONS_KEPT` a preview, of them
    /// `SAMPLED_KEPT` sampled ones, which go before those where something went wrong; at most
    /// `PROJECT_SESSION_BYTES` sealed across a project's previews, the oldest going first. None is
    /// read past the project's days, and the timer pass deletes those; turning the rule off
    /// deletes them all, and a preview's go with it.
    #[test]
    fn sessions_hold_their_caps_and_their_days() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        /// The deployment key, as big as the test wants a sealed session's recording to be.
        struct Padded(AtomicUsize);
        impl crate::ports::Sealer for Padded {
            fn seal(&self, aad: &str, plain: &str) -> String {
                let pad = if aad.starts_with("preview-session:") { self.0.load(Ordering::SeqCst) } else { 0 };
                format!("v1:{}|{}|{}", hex::encode(aad), hex::encode(plain), "x".repeat(pad))
            }
            fn open(&self, aad: &str, sealed: &str) -> Option<String> {
                let rest = sealed.strip_prefix(&format!("v1:{}|", hex::encode(aad)))?;
                String::from_utf8(hex::decode(rest.split('|').next()?).ok()?).ok()
            }
        }
        let (_dir, store) = store();
        let key = std::sync::Arc::new(Padded(AtomicUsize::new(0)));
        store.set_sealer(key.clone()).unwrap();
        let on = crate::Settings { sessions: crate::settings::SessionsRule { on: true, days: 3 }, ..Default::default() };
        store.put_settings("prj_1", &on).unwrap();
        let (a, _) = store.create(&new("chg_a")).unwrap();
        let (b, _) = store.create(&New { key: "pr8".into(), ..new("chg_b") }).unwrap();
        let now = store.now_ms().unwrap();
        let mut n = 0;
        // Kept one after another (each a moment later than the last).
        let mut keep = |preview: &str, why: &[&str]| {
            let k = NewSession { preview, project: "prj_1", user: "usr_ada", handle: "ada", service: "web", path: "/checkout", why, ms: 4000, log: &Default::default() };
            let id = store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap();
            n += 1;
            store.db.write(|c| c.execute("UPDATE sessions SET at = ? WHERE id = ?", params![now - 100_000 + n, id]).map_err(Error::from)).unwrap();
            id
        };
        let since = now - days_ms(3);
        let samples: Vec<String> = (0..8).map(|_| keep(&a.id, &[])).collect();
        let kept = store.sessions(&a.id, since).unwrap();
        assert_eq!(kept.len(), crate::recording::SAMPLED_KEPT, "a few samples");
        assert!(kept.iter().all(|s| samples[3..].contains(&s.id)), "the latest of them");
        let errors: Vec<String> = (0..crate::recording::SESSIONS_KEPT + 10).map(|_| keep(&a.id, &["error"])).collect();
        let kept = store.sessions(&a.id, since).unwrap();
        assert_eq!(kept.len(), crate::recording::SESSIONS_KEPT);
        assert!(kept.iter().all(|s| s.why == ["error"] && errors[10..].contains(&s.id)), "samples go first, then the oldest");
        assert_eq!((kept[0].by.as_str(), kept[0].path.as_str(), kept[0].ms), ("ada", "/checkout", 4000));
        assert_eq!(store.session(&a.id, &kept[0].id, since).unwrap().map(|k| k.json), Some(r#"{"v":1}"#.to_string()));
        // Past the project's days: never read, and gone at the timer's pass.
        store.db.write(|c| c.execute("UPDATE sessions SET at = at - ? WHERE preview_id = ?", params![days_ms(3), a.id]).map_err(Error::from)).unwrap();
        assert!(store.sessions(&a.id, since).unwrap().is_empty());
        assert!(store.session(&a.id, &kept[0].id, since).unwrap().is_none());
        assert_eq!(store.expire_sessions().unwrap(), crate::recording::SESSIONS_KEPT);
        // A project's bytes: past its cap, its oldest sessions go, whichever preview keeps them.
        let big = 4 << 20;
        key.0.store(big, Ordering::SeqCst);
        let in_a: Vec<String> = (0..10).map(|_| keep(&a.id, &["request"])).collect();
        let in_b: Vec<String> = (0..10).map(|_| keep(&b.id, &["rage"])).collect();
        // Each sealed a little past `big`.
        let fit = crate::recording::PROJECT_SESSION_BYTES / (big + 1);
        let (left_a, left_b) = (store.sessions(&a.id, since).unwrap(), store.sessions(&b.id, since).unwrap());
        assert_eq!(left_a.len() + left_b.len(), fit, "{} MiB a project", crate::recording::PROJECT_SESSION_BYTES >> 20);
        assert_eq!(left_b.len(), 10, "the newest stay");
        assert!(left_a.iter().all(|s| in_a[in_a.len() + in_b.len() - fit..].contains(&s.id)), "the oldest went");
        assert!(in_b.iter().all(|id| left_b.iter().any(|s| &s.id == id)));
        // A preview's go with it; the rule turned off takes the rest.
        store.remove(&b.id).unwrap();
        assert!(store.sessions(&b.id, since).unwrap().is_empty());
        assert!(!store.sessions(&a.id, since).unwrap().is_empty());
        store.put_settings("prj_1", &crate::Settings::default()).unwrap();
        assert!(store.sessions(&a.id, since).unwrap().is_empty(), "off keeps nothing");
        let late = NewSession { preview: &a.id, project: "prj_1", user: "usr_ada", handle: "ada", service: "web", path: "/", why: &["error"], ms: 1, log: &Default::default() };
        assert_eq!(store.keep_session(&late, r#"{"v":1}"#).unwrap(), None, "an upload read while it was on keeps nothing once it's off");
    }

    /// A failed flow's run's recording (docs/previews.md, "A failed flow's run as a replay"): kept
    /// beside its run with the preview's values masked and only roll's steps in it; counted with the
    /// project's sessions, so past the project's bytes the oldest goes first, whichever it is; and
    /// gone with its run when the next replaces it, and with its flow.
    #[test]
    fn a_failed_flows_recording_is_masked_capped_and_goes_with_its_run() {
        use crate::flows::{FlowFailure, FlowFrom, FlowStep, LastRun};
        use std::sync::atomic::{AtomicUsize, Ordering};
        /// The deployment key, as big as the test wants sealed sessions and flows' recordings.
        struct Padded {
            session: AtomicUsize,
            flow: AtomicUsize,
        }
        impl crate::ports::Sealer for Padded {
            fn seal(&self, aad: &str, plain: &str) -> String {
                let pad = if aad.starts_with("preview-session:") { self.session.load(Ordering::SeqCst) } else if aad.starts_with("preview-flow-recording:") { self.flow.load(Ordering::SeqCst) } else { 0 };
                format!("v1:{}|{}|{}", hex::encode(aad), hex::encode(plain), "x".repeat(pad))
            }
            fn open(&self, aad: &str, sealed: &str) -> Option<String> {
                let rest = sealed.strip_prefix(&format!("v1:{}|", hex::encode(aad)))?;
                String::from_utf8(hex::decode(rest.split('|').next()?).ok()?).ok()
            }
        }
        let (_dir, store) = store();
        let key = std::sync::Arc::new(Padded { session: AtomicUsize::new(0), flow: AtomicUsize::new(0) });
        store.set_sealer(key.clone()).unwrap();
        store.put_settings("prj_1", &crate::Settings { sessions: crate::settings::SessionsRule { on: true, days: 3 }, ..Default::default() }).unwrap();
        let (a, _) = store.create(&new("chg_a")).unwrap();
        let from = FlowFrom { preview: a.id.clone(), repo: None, service: None, session: None, note: None, spec: None };
        let flow = store.create_flow("prj_1", "checkout", "/", &[FlowStep::Click("#pay".into()), FlowStep::Shot], &from, "ada").unwrap();
        // The page's recording: an error carrying one of the preview's values, and a step of its own.
        let secret = "sk_live_51Hx9page";
        let page = serde_json::json!({ "v": 1, "path": "/", "at": 5000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [{ "i": 1, "p": 0, "n": "html" }] },
            { "k": "error", "t": 3000, "m": format!("TypeError: bad key {secret}") },
            { "k": "step", "t": 100, "n": 9, "why": "the page's own" },
        ] });
        let take = crate::recording::FlowTake { flow: "checkout".into(), steps: vec![crate::recording::StepAt { n: 1, t: 2000 }], json: page.to_string() };
        let failed = FlowFailure { step: 1, why: "click #pay: nothing matched".into() };
        let json = crate::recording::flow_run(&take, &failed, Some(&[secret.to_string()])).unwrap();
        let now = store.now_ms().unwrap();
        let run = |failed: Option<FlowFailure>| LastRun { preview: a.id.clone(), head: "cs_1".into(), at: now - 50_000, failed, checkpoints: Vec::new(), on_copy: true, own_data: None, retried: None, recent: Vec::new(), recent_changes: Vec::new(), engines: Vec::new(), engine_recent: Vec::new(), version: 0, needs_sign_in: false, recording: false };
        let watchable = || store.flow("prj_1", &flow.id).unwrap().unwrap().last_run.is_some_and(|r| r.recording);
        store.set_flow_run("prj_1", "checkout", &run(Some(failed.clone())), false, Some(&json)).unwrap();
        let (kept, on) = store.flow_recording("prj_1", &flow.id).unwrap().expect("kept beside its run");
        assert_eq!(on, a.id);
        assert!(!kept.contains(secret) && kept.contains("TypeError: bad key ***"), "masked: {kept}");
        let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
        let steps: Vec<&serde_json::Value> = kept["events"].as_array().unwrap().iter().filter(|e| e["k"] == "step").collect();
        assert_eq!(steps, [&serde_json::json!({ "k": "step", "t": 2000, "n": 1, "why": "click #pay: nothing matched" })], "roll's steps only");
        assert!(watchable());
        // Counted with the project's sessions: past its bytes the oldest goes, this one first.
        key.flow.store(8 << 20, Ordering::SeqCst);
        store.set_flow_run("prj_1", "checkout", &run(Some(failed.clone())), false, Some(&json)).unwrap();
        key.session.store(4 << 20, Ordering::SeqCst);
        let k = NewSession { preview: &a.id, project: "prj_1", user: "usr_ada", handle: "ada", service: "web", path: "/", why: &["error"], ms: 1, log: &Default::default() };
        let sessions: Vec<String> = (0..15).map(|_| store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap()).collect();
        assert!(store.flow_recording("prj_1", &flow.id).unwrap().is_none() && !watchable(), "the oldest went");
        assert_eq!(store.sessions(&a.id, 0).unwrap().len(), sessions.len(), "the sessions after it stay");
        // Gone with its run: the next run (main's, which keeps none) replaces it.
        key.flow.store(0, Ordering::SeqCst);
        key.session.store(0, Ordering::SeqCst);
        store.set_flow_run("prj_1", "checkout", &run(Some(failed.clone())), false, Some(&json)).unwrap();
        assert!(watchable());
        store.set_flow_run("prj_1", "checkout", &run(None), true, None).unwrap();
        assert!(store.flow_recording("prj_1", &flow.id).unwrap().is_none() && !watchable(), "gone with its run");
        // And with its flow.
        store.set_flow_run("prj_1", "checkout", &run(Some(failed)), false, Some(&json)).unwrap();
        store.delete_flow("prj_1", &flow.id, "ada").unwrap();
        let left: i64 = store.db.read(|c| c.query_row("SELECT COUNT(*) FROM flow_recordings", params![], |r| r.get(0))).unwrap();
        assert_eq!(left, 0);
    }

    /// A project's saved filters of its sessions: listed in the order they were made, each name
    /// once, at most `SAVED_FILTERS` of them; deleted only through their own project, and gone
    /// with its settings.
    #[test]
    fn saved_session_filters_are_their_projects() {
        let (_dir, store) = store();
        let f = |q: &str| serde_json::json!({ "did": "visit:/checkout", "then": ["error"], "q": q });
        let first = store.save_session_filter("prj_1", "Checkout errors", &f("pay"), "ada").unwrap();
        let second = store.save_session_filter("prj_1", "Slow carts", &f("cart"), "bob").unwrap();
        store.save_session_filter("prj_2", "Checkout errors", &f("other"), "eve").unwrap();
        assert!(matches!(store.save_session_filter("prj_1", "Checkout errors", &f("again"), "ada"), Err(Error::Conflict(_))), "a name once a project");
        let listed = store.session_filters("prj_1").unwrap();
        assert_eq!(listed, [first.clone(), second.clone()]);
        assert_eq!(listed[0].filter, f("pay"));
        assert!(matches!(store.delete_session_filter("prj_2", &first.id), Err(Error::NotFound(_))), "another project's is none of its");
        store.delete_session_filter("prj_1", &first.id).unwrap();
        assert_eq!(store.session_filters("prj_1").unwrap(), [second]);
        for n in 1..SAVED_FILTERS {
            store.save_session_filter("prj_1", &format!("f{n}"), &f(""), "ada").unwrap();
        }
        assert!(matches!(store.save_session_filter("prj_1", "one more", &f(""), "ada"), Err(Error::Conflict(_))), "at most {SAVED_FILTERS}");
        store.delete_settings("prj_1").unwrap();
        assert!(store.session_filters("prj_1").unwrap().is_empty() && store.session_filters("prj_2").unwrap().len() == 1);
    }

    /// A kept session's pictures and fonts count toward its project's `PROJECT_SESSION_BYTES`
    /// with its sessions, each once however many sessions show it: a new one that would pass the
    /// cap isn't kept, one the project counts already is, and a session pushed out by a newer one
    /// takes with it the ones only it showed, in the same write.
    #[test]
    fn a_replays_assets_count_once_toward_the_projects_sessions() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        /// The deployment key, sealing a session's recording and an asset as big as the test wants.
        struct Padded(AtomicUsize);
        impl crate::ports::Sealer for Padded {
            fn seal(&self, aad: &str, plain: &str) -> String {
                let pad = if aad.starts_with("preview-session:") || aad.starts_with("preview-replay-asset:") { self.0.load(Ordering::SeqCst) } else { 0 };
                format!("v1:{}|{}|{}", hex::encode(aad), hex::encode(plain), "x".repeat(pad))
            }
            fn open(&self, aad: &str, sealed: &str) -> Option<String> {
                let rest = sealed.strip_prefix(&format!("v1:{}|", hex::encode(aad)))?;
                String::from_utf8(hex::decode(rest.split('|').next()?).ok()?).ok()
            }
        }
        let (_dir, store) = store();
        store.set_sealer(std::sync::Arc::new(Padded(AtomicUsize::new(20 << 20)))).unwrap();
        store.put_settings("prj_1", &crate::Settings { sessions: crate::settings::SessionsRule { on: true, days: 3 }, ..Default::default() }).unwrap();
        let (a, _) = store.create(&new("chg_a")).unwrap();
        let now = store.now_ms().unwrap();
        let mut n = 0;
        // Each session and each asset about 20 MiB sealed, against the project's 64.
        let mut keep = || {
            let k = NewSession { preview: &a.id, project: "prj_1", user: "usr_ada", handle: "ada", service: "web", path: "/", why: &["error"], ms: 1, log: &Default::default() };
            let id = store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap();
            n += 1;
            store.db.write(|c| c.execute("UPDATE sessions SET at = ? WHERE id = ?", params![now - 100_000 + n, id]).map_err(Error::from)).unwrap();
            id
        };
        let (s1, s2) = (keep(), keep());
        assert_eq!(store.keep_replay_asset(&a.id, &s1, "p0", "image/png", b"hero").unwrap(), AssetKept::New);
        assert_eq!(store.keep_replay_asset(&a.id, &s2, "p0", "image/png", b"hero").unwrap(), AssetKept::Shared, "counted once");
        assert_eq!(store.keep_replay_asset(&a.id, &s2, "f0", "font/woff2", b"font").unwrap(), AssetKept::Over, "60 MiB and 20 more is past 64");
        assert_eq!(store.replay_asset(&a.id, &s2, "p0").unwrap(), Some(("image/png".to_string(), b"hero".to_vec())));
        assert_eq!(store.replay_asset(&a.id, &s2, "f0").unwrap(), None);
        // A third: the oldest goes, and the picture it showed stays for the one that shows it still.
        let s3 = keep();
        let since = now - days_ms(3);
        let left = |store: &Store| store.sessions(&a.id, since).unwrap().into_iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(left(&store), [s3.clone(), s2.clone()]);
        assert_eq!(store.replay_assets_kept(&a.id).unwrap().0, 1);
        // A fourth: the next oldest goes, and with it the picture nothing else shows.
        let s4 = keep();
        assert_eq!(left(&store), [s4, s3]);
        assert_eq!(store.replay_assets_kept(&a.id).unwrap(), (0, 0));
        assert_eq!(store.keep_replay_asset(&a.id, &s2, "p0", "image/png", b"hero").unwrap(), AssetKept::Gone, "its session is gone");
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap();
        (dir, s)
    }

    fn new(change: &str) -> New {
        New {
            project_id: "prj_1".into(),
            key: "pr7".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some(change.into()),
            branch: Some("feat".into()),
            number: Some(7),
            title: "t".into(),
            github_pr: Some(7),
            head: "cs_1".into(),
            trusted: true,
            state: State::Creating,
            expires_at: None,
            created_by: "roll".into(),
        }
    }

    #[test]
    fn one_preview_per_change_with_unique_slugs_and_hosts() {
        let (_d, s) = store();
        let (a, made) = s.create(&new("chg_1")).unwrap();
        assert!(made);
        assert_eq!(a.slug, "pr7-shop");
        let (again, made) = s.create(&new("chg_1")).unwrap();
        assert!(!made && again.id == a.id, "the change's preview, not a second one");
        let (b, _) = s.create(&new("chg_2")).unwrap();
        assert_ne!(b.slug, a.slug);
        assert!(b.slug.starts_with("pr7-shop-"));
        let url = |h: &str| format!("http://{h}.preview.test");
        let web = s.want_service(&a.id, "web", "acme/web", "cs_1", 512, &url).unwrap();
        assert_eq!(web.host, "web-pr7-shop");
        assert_eq!(web.url, "http://web-pr7-shop.preview.test");
        assert_eq!(s.service_for_host("web-pr7-shop").unwrap(), Some((a.id.clone(), "web".into())));
        // The branched resource names its preview, for scoped tokens.
        s.want_resources(&a.id, &[(Kind::Postgres, "prj_db".into(), Mode::Branch)]).unwrap();
        s.set_resource(&a.id, Kind::Postgres, "prj_db", |r| r.r#ref = Some("br_9".into())).unwrap();
        assert_eq!(s.environment_of("postgres", "br_9").unwrap(), Some(Environment { preview_id: a.id.clone(), project_id: "prj_1".into() }));
        assert_eq!(s.environment_of("postgres", "prj_db").unwrap(), None, "the parent isn't a preview's");
        s.remove(&a.id).unwrap();
        assert_eq!(s.environment_of("postgres", "br_9").unwrap(), None);
    }

    /// What a flow ran on main is kept for its newest revisions only, and a project's newest within
    /// its bytes: the oldest go first.
    #[test]
    fn a_flows_coverage_keeps_its_newest_heads_within_the_projects_bytes() {
        use crate::coverage::{Covered, HEADS_KEPT, PROJECT_BYTES};
        let (_dir, s) = store();
        let one = |n: usize| Covered { sources: vec![format!("src/{n}.ts")], ..Default::default() };
        for n in 0..=HEADS_KEPT {
            s.keep_flow_coverage("prj_1", "checkout", "web", &format!("cs_{n}"), "d", &one(n)).unwrap();
        }
        let at = |flow: &str, rev: &str| s.flow_coverage("prj_1", "web", rev).unwrap().into_iter().any(|(f, ..)| f == flow);
        assert!(!at("checkout", "cs_0") && (1..=HEADS_KEPT).all(|n| at("checkout", &format!("cs_{n}"))), "the oldest head's went");
        // Flows of about a MiB each at one head: past the project's bytes the oldest go.
        let big = Covered { sources: (0..3500).map(|i| format!("src/{}/{i}.ts", "x".repeat(290))).collect(), ..Default::default() };
        let n = PROJECT_BYTES / serde_json::to_string(&big).unwrap().len() + 2;
        for f in 0..n {
            s.keep_flow_coverage("prj_1", &format!("f{f}"), "web", "cs_big", "d", &big).unwrap();
        }
        assert!(!at("f0", "cs_big") && !at("checkout", "cs_5") && at(&format!("f{}", n - 1), "cs_big"), "the oldest went first");
        let total: usize = s.flow_coverage("prj_1", "web", "cs_big").unwrap().iter().map(|(.., c)| serde_json::to_string(c).unwrap().len()).sum();
        assert!(total <= PROJECT_BYTES, "{total}");
    }
}

