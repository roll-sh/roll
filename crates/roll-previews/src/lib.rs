//! roll previews (docs/previews.md): for one change or pull request in a workspace project, a
//! branch of every data resource, every service deployed at the change's head, and a secrets
//! environment wired to the branches, all asleep until someone looks.
//!
//! - [`store`] holds previews, their resources and services, and each project's rules, in one
//!   `code_sql` database (SQLite on one node, the system database's `previews` schema on many).
//! - [`ports`] is what previews drive: a [`ports::Brancher`] per data product, [`ports::Apps`]
//!   for services, [`ports::Secrets`], and [`ports::Source`] (roll code's changes and trees).
//! - [`engine`] is the reconciler that converges every preview to its desired state.
//! - [`runtime`] runs services as containers that start on the first request and stop when
//!   idle, until roll apps provides [`ports::Apps`].
//! - [`api`] serves `/v1/previews`.

/// What a preview of `repo` stands as on its project's canvas: the repo, or a Git URL service's
/// preview (`git:<service>`) the service (as `discover` checks it still stands).
pub fn canvas_resource(repo: &str) -> (roll_workspace::Kind, &str) {
    match repo.strip_prefix("git:") {
        Some(svc) => (roll_workspace::Kind::Service, svc),
        None => (roll_workspace::Kind::Repo, repo),
    }
}

pub mod api;
pub mod code;
pub mod cost;
pub mod coverage;
pub mod engine;
pub mod flows;
/// The intercepting egress step (`roll-intercept`), as previews names it.
pub use roll_intercept as intercept;
pub mod glob;
pub mod image_builder;
pub mod ports;
pub mod recording;
pub mod mail;
pub mod mask;
pub mod names;
pub mod neon;
pub mod notes;
pub mod oauth;
pub mod openapi;
pub mod page;
pub mod runtime;
pub mod schema;
pub mod settings;
pub mod store;
pub mod subset;
pub mod suggest;
pub mod visit;
pub mod visual;

pub use engine::{Engine, MaskedBranch};
pub use settings::Settings;
pub use store::{Environment, Store};

use serde::{Deserialize, Serialize};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(String),
    /// A 401: the token or session a request came with ended before all of it was here.
    #[error("{0}")]
    SignedOut(String),
    /// Too many at once (roll code's comments a minute, when a person asks a bot): a 429.
    #[error("{0}")]
    TooMany(String),
    /// Something this needs couldn't be read just now, and nothing was changed: a 503.
    #[error("{0}")]
    Unavailable(String),
    /// The same, and it may be asked again in so many seconds.
    #[error("{1}")]
    Full(u64, String),
    #[error("{0}")]
    TooLarge(String),
    /// 403 with roll secrets' code (and a lasting approval's registration): what a person asks
    /// for before saving again (docs/previews.md, "Secrets"). Boxed: the error stays small.
    #[error("{}", .0.why)]
    ApprovalRequired(Box<ports::Approval>),
    /// A project's stored preview rules that this server can't read (a newer version's, damaged,
    /// or sealed with a key it doesn't have): a 409. Never the default rules instead, which would
    /// copy data its project said to leave out.
    #[error("{project}'s preview rules can't be read here ({why}): nothing is copied and no preview starts by them until they can be")]
    RulesUnread { project: String, why: String },
    #[error("previews database: {0}")]
    Db(#[from] code_sql::Error),
    #[error("{0}")]
    Internal(String),
}

/// What a preview says while its project's rules can't be read ([`Error::RulesUnread`]).
pub const RULES_UNREAD: &str = "The preview's rules can't be read, so no data was copied.";

impl From<roll_uploads::Error> for Error {
    fn from(e: roll_uploads::Error) -> Error {
        let said = e.to_string();
        match e {
            roll_uploads::Error::TooLarge(_) => Error::TooLarge(said),
            roll_uploads::Error::Broken(_) => Error::BadRequest(said),
            roll_uploads::Error::Full(_) => Error::Full(roll_uploads::AGAIN, said),
            roll_uploads::Error::Failed(_) => Error::Internal(said),
        }
    }
}

impl From<roll_workspace::Error> for Error {
    fn from(e: roll_workspace::Error) -> Error {
        match e {
            roll_workspace::Error::NotFound(m) => Error::NotFound(m),
            roll_workspace::Error::BadRequest(m) => Error::BadRequest(m),
            roll_workspace::Error::Conflict(m) => Error::Conflict(m),
            other => Error::Internal(other.to_string()),
        }
    }
}

/// A data product a preview branches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Postgres,
    Redis,
    Bucket,
    Nosql,
    Stream,
    Queue,
    Tasks,
    Search,
    /// A Postgres branch from an outside provider's branch API (Neon's, `settings::Database`),
    /// never on a canvas: the project names it in its rules.
    Neon,
}

impl Kind {
    pub const ALL: [Kind; 9] = [Kind::Postgres, Kind::Redis, Kind::Bucket, Kind::Nosql, Kind::Stream, Kind::Queue, Kind::Tasks, Kind::Search, Kind::Neon];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Postgres => "postgres",
            Kind::Redis => "redis",
            Kind::Bucket => "bucket",
            Kind::Nosql => "nosql",
            Kind::Stream => "stream",
            Kind::Queue => "queue",
            Kind::Tasks => "tasks",
            Kind::Search => "search",
            Kind::Neon => "neon",
        }
    }

    pub fn parse(s: &str) -> Result<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s).ok_or_else(|| {
            let all = Kind::ALL.map(Kind::as_str).join(", ");
            Error::BadRequest(format!("unknown resource kind {s:?}: one of {all}"))
        })
    }

    /// Whether a branch of this kind can hold the structure without the data (`Mode::Schema`).
    /// The others only branch everything, so a `schema` rule for them is refused rather than
    /// silently copying production.
    pub fn has_schema_mode(self) -> bool {
        matches!(self, Kind::Postgres | Kind::Nosql | Kind::Stream | Kind::Queue | Kind::Tasks)
    }

    /// Whether a branch of this kind can hold a referentially intact subset of the rows
    /// (`Mode::Subset`): Postgres only.
    pub fn has_subset_mode(self) -> bool {
        self == Kind::Postgres
    }

    /// The data kind of a workspace resource (`None` for a repo).
    pub fn of_workspace(k: roll_workspace::Kind) -> Option<Kind> {
        Kind::parse(k.as_str()).ok().filter(|k| *k != Kind::Neon)
    }

    /// Whether its branches are Postgres databases (roll's own, or an outside provider's): they
    /// go by Postgres's variables (`DATABASE_URL`, `PG*`), counted together for the names.
    pub fn is_postgres(self) -> bool {
        matches!(self, Kind::Postgres | Kind::Neon)
    }
}

/// How a resource is branched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Everything the parent holds, copy-on-write.
    Branch,
    /// The parent's structure (schema, topics, queues), no rows or messages.
    Schema,
    /// The parent's structure and some of its rows, every foreign key holding
    /// (`settings::SubsetRule`). Postgres only.
    Subset,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Branch => "branch",
            Mode::Schema => "schema",
            Mode::Subset => "subset",
        }
    }

    fn parse(s: &str) -> Mode {
        match s {
            "schema" => Mode::Schema,
            "subset" => Mode::Subset,
            _ => Mode::Branch,
        }
    }
}

/// A Git URL service's pull request, as its preview shows it. A fork's runs only at the head a
/// writer approved (`POST …/approve`); a new head waits again.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GitPullView {
    pub number: i64,
    pub url: String,
    pub fork: bool,
    pub approved_head: Option<String>,
    pub approved_by: Option<String>,
}

/// Where a preview is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Waiting for a slot (`max_previews`).
    Queued,
    /// A fork's head nobody has approved (`approve-run`).
    AwaitingApproval,
    Creating,
    Ready,
    Sleeping,
    Updating,
    Failed,
    Deleting,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Queued => "queued",
            State::AwaitingApproval => "awaiting_approval",
            State::Creating => "creating",
            State::Ready => "ready",
            State::Sleeping => "sleeping",
            State::Updating => "updating",
            State::Failed => "failed",
            State::Deleting => "deleting",
        }
    }

    pub fn parse(s: &str) -> Result<State> {
        const ALL: [State; 8] =
            [State::Queued, State::AwaitingApproval, State::Creating, State::Ready, State::Sleeping, State::Updating, State::Failed, State::Deleting];
        ALL.into_iter().find(|k| k.as_str() == s).ok_or_else(|| Error::BadRequest(format!("unknown preview state {s:?}")))
    }
}

/// A preview's routes slower than the same routes on main's preview (`branch`), the slowest
/// against main first, at most [`SlowerRoutes::MAX`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlowerRoutes {
    pub branch: String,
    pub routes: Vec<SlowerRoute>,
    /// The head it was read at: shown only for that head (a push reads it again).
    #[serde(default)]
    pub head: String,
}

impl SlowerRoutes {
    pub const MAX: usize = 5;
}

/// One route (a trace's root span's name, masked) with its p50 and main's, over the last hour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlowerRoute {
    pub name: String,
    pub count: usize,
    pub p50_ms: u64,
    pub main_p50_ms: u64,
    /// The span inside it whose time grew most against main's (Sentry's span comparison): where
    /// the time went. `None` when no span of it did (or main's spans aren't on this node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grew: Option<GrewSpan>,
    /// The project's budget for it (`checks.budget.routes`), when its p50 is over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_ms: Option<u64>,
}

/// A span name's median time in one route's traces (each trace's spans of that name summed: an
/// N+1's 24 queries are one), here and on main's preview (0: main's has none of it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrewSpan {
    pub span: String,
    pub ms: u64,
    pub main_ms: u64,
}

/// A token of roll's issuer for a preview's own service (`GET …/oidc/{token}`): Vercel's OIDC
/// federation's, for a cloud's trust.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OidcToken {
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// A look at a data branch as a reviewer sees it from the sheet (Neon's Tables): its tables, or a
/// table's first rows, read as the branch's own role and read-only (`GET …/data/{resource}`).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Browse {
    Rows { table: String, columns: Vec<String>, rows: Vec<Vec<Option<String>>>, more: bool },
    Tables { tables: Vec<BrowseTable> },
}

/// A table of a branch: its name (`schema.table`) and about how many rows it holds.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct BrowseTable {
    pub name: String,
    pub rows: i64,
}

/// The most rows a look at a table shows.
pub const BROWSE_ROWS: usize = 50;

/// What SQL on a preview's data branch answered (`POST …/data/{resource}/query`), run as the
/// branch's own role: each statement's columns, rows (cells as text) and rows affected, as
/// pg-control's `/query` answers, and whether rows past [`QUERY_ROWS`] or [`QUERY_BYTES`] were
/// left out.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct BranchQuery {
    pub results: Vec<QueryResult>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    pub took_ms: u64,
}

/// One statement's answer in a [`BranchQuery`].
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub affected: u64,
}

/// The most rows SQL on a branch answers, across its statements.
pub const QUERY_ROWS: usize = 500;
/// The most bytes of cells SQL on a branch answers.
pub const QUERY_BYTES: usize = 1 << 20;
/// How long SQL on a branch may run before it's cancelled.
pub const QUERY_MS: u64 = 15_000;
/// The most SQL taken at once.
pub const QUERY_SQL_BYTES: usize = 64 * 1024;

/// One of a preview's secret values in what its pages served (Netlify's secrets scan): which, by
/// the name the preview gets it as (never the value), and where.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ServedSecret {
    pub key: String,
    pub path: String,
}

/// What a screenshot run left out (Chromatic says what it didn't snapshot): the pages past a
/// run's [`settings::MAX_PAGES`] (the project's, the repo's `roll.toml`, widths, modes and states
/// together), and Storybook's stories it didn't take (past [`settings::MAX_STORIES`], or out of
/// its time), with the first few of them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub struct Skipped {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub stories: u32,
    /// The first of those stories, by id (10 at most).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first_stories: Vec<String>,
    /// How many of them the change touched (their own file, or one they import): unreviewed, so
    /// the visual review holds on them ([`UNTAKEN_STORIES`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub touched_stories: u32,
    /// A run's own count of the stories the change touched in all, and of those it took (every
    /// share of a sharded run knows the whole touched set): what a failed share leaves out.
    #[serde(skip)]
    pub touched_total: u32,
    #[serde(skip)]
    pub touched_taken: u32,
    /// The change's stories were chosen by its files alone: its Storybook served no module graph
    /// (`preview-stats.json`, `--stats-json`; a `storybook dev` server has none), so a story that
    /// imports a changed file from elsewhere may be among those left.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_files: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Skipped {
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty() && self.stories == 0
    }
}

/// [`Skipped`] at a head (`skipped`, a runtime fact).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct SkippedAt {
    pub head: String,
    pub skipped: Skipped,
}

/// What a preview with no services says (`no_services`).
pub const NO_SERVICES: &str = "no services: roll.toml has no [preview]";

/// A preview whose project has no roll apps services and whose repos' `roll.toml` name none at
/// its head (`no_services`, a runtime fact for that head): it's `ready` with its data only, and
/// says so, with the `[preview]` roll suggests for its repo (docs/previews.md, "A repo without
/// `[preview]`").
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct NoServices {
    /// The head it was said at.
    pub head: String,
    pub why: String,
    /// The section to add to its repo's `roll.toml` (`None`: nothing detected).
    pub suggestion: Option<String>,
    /// How it was detected, or why nothing was.
    pub suggestion_why: Option<String>,
}

/// What a preview's pages served, looked in at a head (`served_secrets`, a runtime fact).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ServedSecrets {
    pub head: String,
    pub secrets: Vec<ServedSecret>,
}

/// `keyed`'s values (name, value) found in `bodies` (path, bytes): each name and path once, at
/// most 20.
pub fn served_secrets(bodies: &[(String, Vec<u8>)], keyed: &[(String, String)]) -> Vec<ServedSecret> {
    let mut out: Vec<ServedSecret> = Vec::new();
    if keyed.is_empty() {
        return out;
    }
    let Ok(ac) = aho_corasick::AhoCorasick::new(keyed.iter().map(|(_, v)| v.as_bytes())) else { return out };
    for (path, bytes) in bodies {
        for m in ac.find_overlapping_iter(bytes.as_slice()) {
            let key = &keyed[m.pattern().as_usize()].0;
            if !out.iter().any(|s| s.key == *key && s.path == *path) {
                out.push(ServedSecret { key: key.clone(), path: path.clone() });
                if out.len() >= 20 {
                    return out;
                }
            }
        }
    }
    out
}

/// A preview's error groups that main's preview (`branch`) doesn't have: how many, and the most
/// frequent few by service and title (masked).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewErrors {
    pub branch: String,
    pub total: usize,
    pub errors: Vec<NewError>,
    /// The head it was read at: shown only for that head (a push reads it again).
    #[serde(default)]
    pub head: String,
}

impl NewErrors {
    pub const MAX: usize = 5;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewError {
    pub service: String,
    pub title: String,
}

/// Someone accepted a preview's regressions against main at one head.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegressionsAccepted {
    pub head: String,
    pub by: String,
    pub at: i64,
    /// A person signed in to roll accepted them (not a token or the operator): a `required`
    /// rule counts only theirs.
    #[serde(default)]
    pub person: bool,
    /// What was accepted (each slower route, `route:<name>`, and new error, `error:<service>:<title>`):
    /// anything else at the same head asks again.
    #[serde(default)]
    pub what: Vec<String>,
    /// How many new errors there were (the record names the most frequent few): more asks again.
    #[serde(default)]
    pub errors_total: usize,
}

impl RegressionsAccepted {
    /// The regressions a record shows, as an acceptance names them.
    pub fn of(routes: Option<&SlowerRoutes>, errors: Option<&NewErrors>) -> Vec<String> {
        let mut what: Vec<String> = routes
            .iter()
            .flat_map(|s| s.routes.iter().flat_map(|r| std::iter::once(format!("route:{}", r.name)).chain(r.budget_ms.map(|b| format!("budget:{}:{b}", r.name)))))
            .chain(errors.iter().flat_map(|n| n.errors.iter().map(|e| format!("error:{}:{}", e.service, e.title)))).collect();
        what.sort();
        what.dedup();
        what
    }
}

/// A preview as the API shows it (docs/previews.md, "HTTP contract").
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Preview {
    pub id: String,
    pub project: String,
    pub slug: String,
    pub repo: String,
    pub change: Option<String>,
    pub number: Option<i64>,
    pub github_pr: Option<i64>,
    pub branch: Option<String>,
    pub title: String,
    pub head: String,
    /// The earlier head the change's own services still run: every push since touched only
    /// paths the project's path filters ignore (`None`: they run `head`).
    pub runs: Option<String>,
    pub trusted: bool,
    /// A fork's preview (code from someone who can't push): its title, and anything its code
    /// wrote, are outside text, which roll MCP's lockdown keeps from a model (`outside: true`, as
    /// roll code marks a fork's change).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
    pub desired: Desired,
    pub state: State,
    pub error: Option<String>,
    /// Its converges that failed in a row (0 once one works): the next is attempt `attempts + 1`.
    pub attempts: i64,
    /// A failed preview's next try, on the backoff (15 s × 2ⁿ, at most 10 minutes), ms; `None`
    /// otherwise.
    pub next_at: Option<i64>,
    pub url: Option<String>,
    /// `url` as roll hands it out: with the access token when the project's previews need a
    /// link (`access: "link"`).
    pub share_url: Option<String>,
    /// The page the change is about (`@roll preview open /checkout`, a `Preview:` line in its
    /// description, `POST /v1/previews`' `page`): a path of its first service's, checked by
    /// [`page::check`]. Left out: its first page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// Where Open lands when it has a `page`: `share_url` at that page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_url: Option<String>,
    pub services: Vec<Service>,
    pub resources: Vec<Resource>,
    pub cost: cost::Cost,
    /// How the Postgres branches' schema differs from their parents' once the change's
    /// `release` (or seed) ran at `head`: `+ …` added, `- …` removed (`schema::diff`). `None`:
    /// not known (no Postgres branch, or not read yet).
    pub schema_changes: Option<Vec<String>>,
    /// The project's other open changes whose schema changes touch the same tables (PlanetScale's
    /// conflicting deploy requests): whichever lands second migrates a table the first changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema_overlaps: Vec<SchemaOverlap>,
    /// What in `schema_changes` would hurt production when the change lands (`schema::risks`:
    /// a dropped table or column, a type change, a column made NOT NULL).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema_risks: Vec<String>,
    /// Its release rehearsed on the parents' data as it is now (PlanetScale's deploy requests
    /// check against today's production): asked for at a head, then how it went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rehearsal: Option<Rehearsal>,
    /// Main's code on a copy of its migrated data, at its head (see [`MainOnChange`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_on_change: Option<MainOnChange>,
    /// Its recent requests replayed against main's preview, at its head (see [`Replay`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<Replay>,
    /// Columns the project's rules show more of than their database does (a NoSQL database's own
    /// masks): what the database hides is hidden in its branches too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masks_kept: Vec<MaskKept>,
    /// Columns its branches were masked with by default (they look like people's data, and no
    /// rule names them): a rule, or `keep`, says otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masked_by_default: Vec<MaskedByDefault>,
    /// The project's `release` (migrations) at its last head: how long it took on this
    /// preview's data, which is the parent's (PlanetScale's deploy requests show this before a
    /// merge: what's slow here locks production as long).
    pub release: Option<ReleaseRun>,
    /// Kept past its TTL until then (`POST …/keep`); a landed or closed change still ends it.
    pub kept_until: Option<i64>,
    /// What its code may reach (`Settings::egress_for`): a fork's is `roll` by default though the
    /// project's previews reach anything, so a call outside roll failing is explained on it.
    pub reaches: crate::settings::EgressRule,
    /// The pull request a Git URL service's preview is of (roll apps' push hook): `None` for a
    /// branch's and for roll code's (theirs is `number`/`github_pr`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull: Option<GitPullView>,
    /// When it goes unless it's used or kept, said once that's close (a day, or a quarter of a
    /// shorter TTL): the change, its pull request and the sheet warn.
    pub goes_at: Option<i64>,
    /// The project that reports a Git URL service's pull request (`roll/preview`, the comment),
    /// when it's another one: the service is on two projects' canvases, each has a preview of the
    /// branch, and only the one that has had it longest speaks for it (`Engine::refresh_voice`). Its name on the
    /// operator's projects; "another project" on a person's.
    pub reported_by: Option<String>,
    /// Earlier pushes of the change's services, still reachable (newest first; the last
    /// [`store::PINNED_KEEP`] per service).
    pub earlier: Vec<Pinned>,
    /// Earlier pushes it no longer keeps (the latest [`store::GONE_KEPT`], newest first): their
    /// links answer 410, and a `startable` one starts again (`POST …/pushes/{revision}/start`).
    pub gone: Vec<Gone>,
    /// Production's browser checks on this head (roll apps runs them on a preview's deployment as
    /// it goes live): each one's state, read until each has run.
    pub browser_checks: Vec<BrowserCheck>,
    /// Whether they were read at this head at all: a new head has none until its preview is up
    /// and roll apps is asked, which isn't the same as production having none.
    pub browser_checks_read: bool,
    /// The project's rule for them (`check`, `required`), when it's more than showing them.
    pub browser_checks_rule: Option<String>,
    /// The earlier pushes' own copies of its data: how many, what they hold and keep costing
    /// (counted in `cost` with its branches').
    pub copies: Copies,
    /// When its screenshot was taken (`GET …/screenshot`), if it has one.
    pub screenshot_at: Option<i64>,
    /// How much the page changed since the screenshot at an earlier head (`GET
    /// …/screenshot?previous=1` is that one).
    pub visual_change: Option<VisualChange>,
    /// It also has a phone-width screenshot (`GET …/screenshot?view=phone`).
    pub phone_screenshot: bool,
    /// The branch its change is into, when that isn't its repo's default branch (roll code's
    /// `base_branch`): what it's compared with is that branch's preview when the project has one,
    /// else main's (each comparison names the branch it was made with).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The changes its project's other repos run at here, in place of their usual heads
    /// (`@roll preview with acme/api#481`; docs/previews.md, "Another change's service in this
    /// preview"), by repo: a service whose `repo` is one of these runs that change's head.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<With>,
    /// How much its page differs from the preview it's compared with: the project's preview of
    /// the default branch, or of the branch its change is into (`base_branch`) when the project
    /// has one (`GET …/screenshot?base=1` is that one's), when the project has one.
    pub base_change: Option<BaseChange>,
    /// The project's other pages (`checks.pages`) at the latest screenshot.
    pub pages: Vec<PageCheck>,
    /// Whether how its pages look against the baseline was accepted (`github.visual_review`).
    pub visual_review: Option<VisualReview>,
    /// Who signs off on the change's preview as a whole, and who has at this head (the project's
    /// `sign_off`; docs/previews.md, "A sign-off from the people you name").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_off: Option<SignOff>,
    /// How fast the first service's page loaded at this head, and at the head before.
    pub page_speed: Option<PageSpeedView>,
    /// What went wrong while that page loaded (at the latest screenshot's head).
    pub page_health: Option<PageHealth>,
    /// What a screen reader can't name on that page (at the latest screenshot's head).
    pub page_a11y: Option<PageA11y>,
    /// Its first page's own links that are broken, of those checked (with the screenshot).
    pub page_links: Option<PageLinks>,
    /// Its traces' routes clearly slower than main's preview's same routes (`…/routes`), as its
    /// holder last read them (about once a minute, while the project keeps traces).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slower_routes: Option<SlowerRoutes>,
    /// Its error groups main's preview doesn't have, as its holder last read them (every few
    /// minutes: Sentry's new issues in a release).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_errors: Option<NewErrors>,
    /// Its secret values its pages served at its head, by name and path (never the value).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub served_secrets: Vec<ServedSecret>,
    /// It has no services at its head: its project has no roll apps services and its repos'
    /// `roll.toml` no `[preview]` (still `ready`, with its data only), with what roll suggests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_services: Option<NoServices>,
    /// What its latest screenshot run left out at its head (pages past a run's ten, stories past
    /// forty or out of time), so a cut list is never a silent one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Skipped>,
    /// The project's rule for regressions against main's (`check`, `required`), when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regressions: Option<String>,
    /// The project's rule for its release at each head (`check`, `required`), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_checks: Option<String>,
    /// Who accepted its regressions at its head (`POST …/regressions/accept`); a new head asks again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regressions_accepted: Option<RegressionsAccepted>,
    /// Whether it was compared with main's preview at its head (errors, and routes when the
    /// project keeps traces): until then nothing above says "no regressions".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub regressions_compared: bool,
    /// The keys it holds as placeholders, and what its egress proxy swapped or refused for them
    /// (docs/previews.md, "Keys a preview never holds"). Never a value or a placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intercepted: Option<Intercepted>,
    /// Its open notes, counted: only a list's rows carry it (`GET /v1/previews`, read for all of
    /// them at once), and only one with any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<notes::NoteCount>,
    /// What of it waits on the caller: only `GET /v1/previews?for=me`'s rows carry it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<notes::Waiting>,
    /// How its head came up, step by step (Vercel's and Render's deploy steps): when converging
    /// that head started, and when each step first finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<Timeline>,
    /// The screenshot's signed link (`(expiry, signature)`), for roll code's summary; never in
    /// API answers.
    #[serde(skip)]
    pub screenshot_link: Option<(i64, String)>,
    /// The same for where it differs from the baseline's, when it does (`?diff=base`).
    #[serde(skip)]
    pub diff_link: Option<(i64, String)>,
    /// The open notes on its pages, each with its crop's signed link when it has one (`?note=`),
    /// for roll code's summary (the pull request's comment); filled when reporting, never in API
    /// answers (`GET …/notes` has them).
    #[serde(skip)]
    pub note_links: Vec<(crate::notes::Note, Option<(i64, String)>)>,
    /// Its open notes as the project's `notes` rule counts them (`(open, from outside the
    /// team)`), for roll code's summary; filled when reporting a change's preview, never in API
    /// answers.
    #[serde(skip)]
    pub open_notes: Option<(u32, u32)>,
    pub last_reset_at: Option<i64>,
    pub last_active_at: i64,
    pub expires_at: Option<i64>,
    pub created_by: String,
    /// roll keeps it to compare changes with (`checks.baseline`).
    pub baseline: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A preview's keys held as placeholders: each named with the hosts it's bound to, and how many
/// requests through its egress proxy had a key swapped in, or were refused.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Intercepted {
    pub keys: Vec<HeldKey>,
    #[serde(default)]
    pub swapped: u64,
    #[serde(default)]
    pub refused: u64,
    /// What roll apps' proxies did for its services there (their `pv-` environments' own
    /// placeholders, apps' `intercepted`), since those proxies came up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_apps: Option<AppsIntercepted>,
}

/// A head's way up: `started_at`, then each step once, in order: `data` (its branches made or
/// kept, masked), `setup` (seed, release, schema read), `deploy` (every service live), `checks`
/// (health paths answered), `ready`. A new head starts a new one; a reset at the same head keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub head: String,
    pub started_at: i64,
    pub steps: Vec<TimelineStep>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelineStep {
    pub step: String,
    pub at: i64,
}

/// roll apps' interception for a preview's `pv-` environments: requests filtered, placeholders
/// swapped, and the latest refusals' reasons (masked as its logs are; never a value).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppsIntercepted {
    pub requests: u64,
    pub swapped: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldKey {
    pub key: String,
    pub hosts: Vec<String>,
}

impl Preview {
    /// As a list carries it (`GET /v1/previews`): every count a row and its tags read, without
    /// what only its own view shows (each page's accessibility issues, links and comparison, the
    /// first page's issues' markup, selectors and axe-core's words, the words against main). A project of
    /// fifty previews with many violations would otherwise send megabytes per list.
    pub fn light(mut self) -> Preview {
        for p in &mut self.pages {
            (p.a11y, p.links, p.against) = (None, None, None);
        }
        if let Some(a) = &mut self.page_a11y {
            for i in &mut a.issues {
                (i.first, i.help, i.selector) = (None, None, None);
            }
        }
        if let Some(b) = &mut self.base_change {
            b.text = None;
        }
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Desired {
    Active,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Service {
    pub name: String,
    pub repo: String,
    /// Where it answers. Empty for a `worker`, which answers nowhere.
    pub url: String,
    /// A background process beside the preview's web services (`roll.toml` `worker = true`): no
    /// URL, never visited, started and slept with them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worker: bool,
    #[serde(skip)]
    pub host: String,
    /// The changeset it should run.
    pub revision: Option<String>,
    /// The changeset it was last deployed at.
    pub deployed: Option<String>,
    pub state: ServiceState,
    pub error: Option<String>,
    pub memory_mb: i64,
    /// `url` with the access token, when one is needed.
    pub share_url: Option<String>,
}

/// Whether a preview is awake: one of its web services runs. Its workers run beside them and
/// say nothing of it by themselves (one still stopping doesn't make a preview awake); only a
/// preview with no web service at all is awake while a worker runs.
pub fn awake(services: &[Service]) -> bool {
    let web = services.iter().any(|s| !s.worker);
    services.iter().any(|s| s.state == ServiceState::Running && (!web || !s.worker))
}

/// What went wrong while the page loaded for its screenshot: uncaught exceptions and console
/// errors, requests that failed or answered 4xx/5xx. The page's own words, so one line each,
/// bounded, and only ever shown.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct PageHealth {
    pub errors: u32,
    pub first_error: Option<String>,
    pub failed: u32,
    pub first_failed: Option<String>,
    /// Two captures of it a second apart differ: it moves by itself (a clock, a carousel), so a
    /// visual change on it may be only that.
    #[serde(default)]
    pub unstable: bool,
}

impl PageHealth {
    /// How many more errors and failed requests this page had than `main`'s (a script that always
    /// logs isn't the change's to answer for).
    pub fn added_since(&self, main: &PageHealth) -> u32 {
        self.errors.saturating_sub(main.errors) + self.failed.saturating_sub(main.failed)
    }

    /// From what the browser wrote (`errors` and `failed` lists), if it wrote them.
    pub fn parse(json: &str) -> Option<PageHealth> {
        #[derive(serde::Deserialize)]
        struct Raw {
            errors: Vec<String>,
            failed: Vec<String>,
            #[serde(default)]
            unstable: bool,
        }
        let r: Raw = serde_json::from_str(json.trim()).ok()?;
        let line = |s: &String| -> String {
            let one: String = s.lines().next().unwrap_or("").chars().filter(|c| !c.is_control() && *c != '`').take(PAGE_WORDS_WIDE).collect();
            one.trim().to_string()
        };
        Some(PageHealth { errors: r.errors.len().min(50) as u32, first_error: r.errors.first().map(line), failed: r.failed.len().min(50) as u32, first_failed: r.failed.first().map(line), unstable: r.unstable })
    }

    /// Cut to what's shown (200 characters), once it's masked.
    pub fn cut(&mut self) {
        for s in [&mut self.first_error, &mut self.first_failed].into_iter().flatten() {
            cut(s, 200);
        }
    }
}

/// How wide a page's own words are kept until they're masked (a value a cut splits would be left
/// half shown): then they're cut to what's shown (`cut`).
pub const PAGE_WORDS_WIDE: usize = 2000;

/// `s` to its first `n` characters.
pub fn cut(s: &mut String, n: usize) {
    if let Some((i, _)) = s.char_indices().nth(n) {
        s.truncate(i);
    }
}

/// A page's text (`page_text`) to lines of what's shown (200 characters), once it's masked.
pub fn cut_page_text(t: &mut String) {
    *t = t.lines().map(|l| l.chars().take(200).collect::<String>().trim().to_string()).collect::<Vec<_>>().join("\n");
}

/// What a screen reader can't name on the page, and what the document misses, counted by the
/// browser that took the screenshot. The examples are the page's own markup: one bounded line.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct PageA11y {
    /// `images` (no alt), `fields` (no label), `buttons` and `links` (no name), with a count and
    /// the first one's markup; only kinds that have any.
    pub issues: Vec<A11yIssue>,
    /// The document has a language (`<html lang>`) and a title.
    pub lang: bool,
    pub title: bool,
    /// What search engines look for (read in the same session; kept with this report).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seo: Option<PageSeo>,
}

/// The first page's SEO basics (Lighthouse's SEO audit), from its session.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct PageSeo {
    pub description: bool,
    pub viewport: bool,
    pub h1: u32,
    /// A `noindex` in the page's own markup (not roll's header): production would be hidden too.
    pub noindex: bool,
}

impl PageSeo {
    /// Its problems in words, in a fixed order (what's compared with main's).
    pub fn problems(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if !self.description {
            out.push("no meta description");
        }
        if !self.viewport {
            out.push("no viewport");
        }
        match self.h1 {
            0 => out.push("no h1"),
            1 => {}
            _ => out.push("more than one h1"),
        }
        if self.noindex {
            out.push("noindex in its markup");
        }
        out
    }

    /// Problems it has that `main`'s didn't.
    pub fn added_since(&self, main: &PageSeo) -> u32 {
        let had = main.problems();
        self.problems().iter().filter(|p| !had.contains(p)).count() as u32
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct A11yIssue {
    /// One of the four kinds above, or an axe-core rule (`color-contrast`).
    pub kind: String,
    pub count: u32,
    pub first: Option<String>,
    /// axe-core's: `minor`, `moderate`, `serious` or `critical`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<String>,
    /// axe-core's words for the rule (from the page's session: shown as text only, never in a
    /// pull request comment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// Where the first one is: a CSS selector roll's own session wrote for it (an id, or tags,
    /// classes and places), so the toolbar's Review can outline it on the page. Only one that
    /// passes `settings::selector_ok` is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
}

impl PageA11y {
    /// Cut to what's shown (an element's markup 120 characters, the help 200), once it's masked.
    /// A selector is never cut (a shorter one names another element): one that masking changed
    /// (`***`) names nothing, and goes.
    pub fn cut(&mut self) {
        for i in &mut self.issues {
            i.selector.take_if(|s| s.contains("***") || !settings::selector_ok(s));
            if let Some(s) = i.first.as_mut() {
                cut(s, 120);
            }
            if let Some(s) = i.help.as_mut() {
                cut(s, 200);
            }
        }
    }

    /// How many problems this page has: every issue, a missing language and a missing title.
    pub fn problems(&self) -> u32 {
        self.issues.iter().map(|i| i.count).sum::<u32>() + u32::from(!self.lang) + u32::from(!self.title)
    }

    /// How many more problems this page has than `main` (per kind; a language or title it lost),
    /// so a change answers for what it added, not for what main already had (Netlify's checks).
    pub fn added_since(&self, main: &PageA11y) -> u32 {
        let had = |kind: &str| main.issues.iter().find(|i| i.kind == kind).map_or(0, |i| i.count);
        self.issues.iter().map(|i| i.count.saturating_sub(had(&i.kind))).sum::<u32>() + u32::from(!self.lang && main.lang) + u32::from(!self.title && main.title)
    }

    /// From what the browser wrote (its `a11y`), if it wrote that.
    pub fn parse(json: &str) -> Option<PageA11y> {
        #[derive(serde::Deserialize)]
        struct Kind {
            count: u32,
            first: Option<String>,
            #[serde(default)]
            selector: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Rule {
            kind: String,
            count: u32,
            first: Option<String>,
            #[serde(default)]
            impact: Option<String>,
            #[serde(default)]
            help: Option<String>,
            #[serde(default)]
            selector: Option<String>,
        }
        // axe-core's violations by rule, else the session's own four kinds.
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Axe { issues: Vec<Rule>, lang: bool, title: bool },
            Own { images: Kind, fields: Kind, buttons: Kind, links: Kind, lang: bool, title: bool },
        }
        #[derive(serde::Deserialize)]
        struct Report {
            a11y: Raw,
            #[serde(default)]
            seo: Option<PageSeo>,
        }
        let report = serde_json::from_str::<Report>(json.trim()).ok()?;
        let seo = report.seo.map(|s| PageSeo { h1: s.h1.min(1000), ..s });
        let r = report.a11y;
        // The page's session wrote all of it: one printable line each, bounded.
        let text = |s: Option<String>, n: usize| s.map(|s| s.chars().map(|c| if c.is_control() { ' ' } else { c }).filter(|c| *c != '`').take(n).collect::<String>()).filter(|s| !s.trim().is_empty());
        let rule_id = |k: &str| (!k.is_empty() && k.len() <= 60 && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')).then(|| k.to_string());
        let impact = |i: Option<String>| i.filter(|i| ["minor", "moderate", "serious", "critical"].contains(&i.as_str()));
        let selector = |s: Option<String>| s.filter(|s| settings::selector_ok(s));
        match r {
            Raw::Axe { issues, lang, title } => {
                let issues = issues
                    .into_iter()
                    .filter(|r| r.count > 0)
                    .filter_map(|r| Some(A11yIssue { kind: rule_id(&r.kind)?, count: r.count.min(10_000), first: text(r.first, PAGE_WORDS_WIDE), impact: impact(r.impact), help: text(r.help, PAGE_WORDS_WIDE), selector: selector(r.selector) }))
                    .take(50)
                    .collect();
                Some(PageA11y { issues, lang, title, seo })
            }
            Raw::Own { images, fields, buttons, links, lang, title } => {
                let issues = [("images", images), ("fields", fields), ("buttons", buttons), ("links", links)]
                    .into_iter()
                    .filter(|(_, k)| k.count > 0)
                    .map(|(kind, k)| A11yIssue { kind: kind.into(), count: k.count.min(10_000), first: text(k.first, PAGE_WORDS_WIDE), impact: None, help: None, selector: selector(k.selector) })
                    .collect();
                Some(PageA11y { issues, lang, title, seo })
            }
        }
    }
}

/// Something that happened to a preview, for followers (`GET /v1/previews/events`, roll MCP's
/// event feeds): `created`, `ready` (up after a push or its first deploy; never a sleeping one
/// waking), `failed`, `visual_change` (a visual change waits for review, once a head),
/// `browser_checks_passed` or `browser_checks_failed` (production's browser checks have all run on
/// the head, once a head), `note` (a note or a reply said on it: [`notes::NoteEvent`]) or
/// `deleted`. Ids and kinds only, but for a note's: `data` holds the head.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Event {
    pub seq: i64,
    pub at: i64,
    pub kind: String,
    pub project: String,
    pub preview: String,
    pub change: Option<String>,
    pub data: serde_json::Value,
}

/// What a preview's service uses right now (Render's and Railway's metrics): cores of CPU and
/// resident memory, against the memory it runs with. Only a running service has any.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ServiceMetrics {
    pub service: String,
    pub cpu: f64,
    pub memory_bytes: u64,
    pub memory_mb: i64,
}

/// One error in a preview's service's output, grouped (roll apps' Errors, Sentry's issues): a
/// stack trace joined from its lines, or an error line, by its fingerprint (its type and first
/// frames, with what varies taken out). How many, first and last seen (ms), and the newest one
/// whole. Title and sample are masked as its logs are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub struct ErrorGroup {
    #[serde(default)]
    pub service: String,
    pub fingerprint: String,
    pub kind: String,
    pub title: String,
    pub count: u64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub sample: String,
    /// The trace its newest sample names, when the preview keeps that trace (most OpenTelemetry
    /// SDKs log the request's trace id with its error): its spans are one click from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
}

/// `text` with every secret value replaced by `***` (`code_control::ci::mask`), and then, on
/// each line, a value's start (6 characters or more) left at the line's end replaced too: text
/// cut before it was masked (roll apps cuts a log line at 16 KiB, an error's title at 300
/// characters and its sample at 8 KiB) can end inside a value, which masking whole can't find.
pub fn mask_cut(text: &str, values: &[String]) -> String {
    let masked = code_control::ci::mask(text, values);
    let starts: Vec<&[u8]> = values.iter().flat_map(|v| v.lines()).filter(|l| l.trim().len() >= 6).map(str::as_bytes).collect();
    if starts.is_empty() {
        return masked;
    }
    masked
        .split('\n')
        .map(|line| {
            let b = line.as_bytes();
            // The earliest place a value's start runs to the line's end: what's after it goes.
            let cut = starts
                .iter()
                .filter_map(|v| {
                    let from = b.len().saturating_sub(v.len() - 1);
                    (from..b.len().saturating_sub(5)).find(|&i| b[i] == v[0] && v.starts_with(&b[i..]))
                })
                .min();
            // A value starts on a character's first byte, so `i` is one of the line's boundaries.
            match cut {
                Some(i) => format!("{}***", &line[..i]),
                None => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `docker stats --no-stream --format '{{.CPUPerc}}|{{.MemUsage}}'` (`1.23%|84.2MiB / 256MiB`):
/// cores and resident bytes.
pub fn parse_docker_stats(line: &str) -> Option<(f64, u64)> {
    let (cpu, mem) = line.trim().split_once('|')?;
    let cpu: f64 = cpu.trim().trim_end_matches('%').parse().ok()?;
    let used = mem.split('/').next()?.trim();
    let split = used.find(|c: char| c.is_ascii_alphabetic())?;
    let (n, unit) = used.split_at(split);
    let n: f64 = n.trim().parse().ok()?;
    let mult = match unit.trim() {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "KiB" => 1024.0,
        "MB" => 1e6,
        "MiB" => 1024.0 * 1024.0,
        "GB" => 1e9,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((cpu / 100.0, (n * mult) as u64))
}

/// A request to a preview's service through roll (Vercel's request log): when, which service,
/// the method and path (never the query: it can carry a token), the status, and how long until
/// the answer's headers. Where the project keeps traces and roll's own proxy served it, its trace
/// (the one its `traceparent` named, or the one roll's proxy started for it).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct RequestLine {
    pub at: i64,
    pub service: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    /// Its id, said to the browser in the answer's `Server-Timing` (`roll;desc="<id>"`, random:
    /// nothing else of the request), so a kept session joins the browser's timing of it to this
    /// line exactly (docs/previews.md, "One row a request"). Only ever in this node's memory.
    #[serde(skip)]
    pub id: Option<String>,
}

/// The page's speed at the latest screenshot's head, and at the one before (to compare).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PageSpeedView {
    pub now: PageSpeed,
    pub before: Option<PageSpeed>,
}

/// How fast a preview's first page loaded, timed by the browser that took its screenshot. The
/// page reports this about itself, so it's bounded and only ever shown.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct PageSpeed {
    /// Time to its first byte.
    pub ttfb_ms: u32,
    /// Its first contentful paint, when it painted.
    pub fcp_ms: Option<u32>,
    /// Until its load event.
    pub load_ms: u32,
    /// What it fetched (the page and what it loaded).
    pub bytes: u64,
    /// Its largest contentful paint (Core Web Vitals), when it painted one.
    #[serde(default)]
    pub lcp_ms: Option<u32>,
    /// Its cumulative layout shift (the largest session window, as Core Web Vitals counts it).
    #[serde(default)]
    pub cls: Option<f64>,
    /// The project's endpoints (`checks.endpoints`), timed in the same session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<EndpointTime>,
}

/// One endpoint's time (`checks.endpoints`): the median of 10 GETs after one to warm up, and the
/// last one's status (0: no answer).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct EndpointTime {
    pub path: String,
    pub ms: u32,
    pub status: u16,
    /// Its JSON answer's shape, `path types` lines ([`shape_changes`]); empty when it wasn't JSON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shape: Vec<String>,
}

/// A field of an endpoint's JSON answer that main's has and this one doesn't, or whose type
/// widened (Signadot's SmartTests, Optic's traffic diff): what breaks whoever reads it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ShapeChange {
    /// `users[].email`: `[]` an array's elements, `*` an object keyed by ids.
    pub path: String,
    /// Its types in main's answer (`string`, `number|null`).
    pub main: String,
    /// Its types now; `None`: gone.
    pub now: Option<String>,
}

const SHAPE_TYPES: [&str; 7] = ["object", "array", "[]", "string", "number", "boolean", "null"];

/// A shape line as the session writes it: a printable path, a space, known types.
fn shape_line_ok(l: &str) -> bool {
    l.len() <= 200
        && !l.chars().any(|c| c.is_control() || c == '`')
        && l.rsplit_once(' ').is_some_and(|(p, t)| !p.is_empty() && t.split('|').all(|t| SHAPE_TYPES.contains(&t)))
}

/// What a JSON answer lost against main's: fields gone (only the outermost one said) and types
/// that widened (`string` to `number`, or to `string|null`). Fields it gained and types that
/// narrowed break nobody. What sits under an array that's empty on either side isn't known
/// there, so it's never called gone: the two previews' data can differ. At most 10.
pub fn shape_changes(now: &[String], main: &[String]) -> Vec<ShapeChange> {
    use std::collections::{BTreeMap, BTreeSet};
    if now.is_empty() || main.is_empty() {
        return Vec::new();
    }
    let read = |lines: &[String]| -> BTreeMap<String, BTreeSet<String>> {
        lines.iter().filter_map(|l| l.rsplit_once(' ')).map(|(p, t)| (p.to_string(), t.split('|').map(str::to_string).collect())).collect()
    };
    let (now, main) = (read(now), read(main));
    let empty = |m: &BTreeMap<String, BTreeSet<String>>| m.iter().filter(|(_, t)| t.contains("[]") && !t.contains("array")).map(|(p, _)| format!("{p}[]")).collect::<Vec<_>>();
    let unknown: Vec<String> = empty(&now).into_iter().chain(empty(&main)).collect();
    let types = |t: &BTreeSet<String>| t.iter().map(|x| if x == "[]" { "array" } else { x.as_str() }).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join("|");
    let mut gone: Vec<String> = Vec::new();
    let mut out = Vec::new();
    // Sorted: a field comes before what's under it.
    for (p, was) in &main {
        let under = |g: &String| p.starts_with(&format!("{g}.")) || p.starts_with(&format!("{g}[]"));
        if out.len() >= 10 || unknown.iter().any(|u| p.starts_with(u.as_str())) || gone.iter().any(under) {
            continue;
        }
        let was = types(was);
        match now.get(p) {
            None => {
                gone.push(p.clone());
                out.push(ShapeChange { path: p.clone(), main: was, now: None });
            }
            Some(t) => {
                let is = types(t);
                if is.split('|').any(|x| !was.split('|').any(|w| w == x)) {
                    out.push(ShapeChange { path: p.clone(), main: was, now: Some(is) });
                }
            }
        }
    }
    out
}

/// An endpoint's time against the branch's (`base_change.endpoints`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EndpointAgainst {
    pub path: String,
    pub ms: u32,
    pub status: u16,
    /// The branch's, when it timed the same path.
    pub main_ms: Option<u32>,
    /// What its JSON answer lost against the branch's, when both answered 2xx JSON.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shape_changes: Vec<ShapeChange>,
}

impl EndpointAgainst {
    /// Slower than the branch's by half again and by more than 20 ms (noise on fast endpoints
    /// isn't a finding).
    pub fn slower(&self) -> bool {
        self.main_ms.is_some_and(|m| self.ms as u64 * 2 > m as u64 * 3 && self.ms > m + 20)
    }
}

impl PageSpeed {
    /// As a preview's record shows it: its endpoints' shapes stay with the comparison.
    pub fn without_shapes(mut self) -> PageSpeed {
        for e in &mut self.endpoints {
            e.shape.clear();
        }
        self
    }

    /// From what the browser wrote, if it's that and within reason (10 minutes, 10 GiB, a
    /// layout shift up to 100).
    pub fn parse(json: &str) -> Option<PageSpeed> {
        let s: PageSpeed = serde_json::from_str(json.trim()).ok()?;
        let ms = 600_000;
        let mut s = s;
        let ok = s.ttfb_ms <= ms && s.load_ms <= ms && s.fcp_ms.is_none_or(|f| f <= ms) && s.bytes <= 10 << 30;
        // The endpoints the project named, each once and within reason; anything else dropped.
        let mut seen = Vec::new();
        s.endpoints.retain_mut(|e| {
            let keep = crate::settings::page_path_ok(&e.path) && e.ms <= 60_000 && e.status <= 599 && !seen.contains(&e.path) && seen.len() < crate::settings::MAX_ENDPOINTS;
            if keep {
                seen.push(e.path.clone());
                // Its shape: whole lines as the session writes them, at most 100.
                e.shape.retain(|l| shape_line_ok(l));
                e.shape.truncate(100);
            }
            keep
        });
        (ok && s.lcp_ms.is_none_or(|l| l <= ms) && s.cls.is_none_or(|c| c.is_finite() && (0.0..=100.0).contains(&c))).then_some(s)
    }
}

/// A link that opens a preview until it expires, for someone outside the team.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Share {
    /// `shr_…`
    pub id: String,
    pub expires_at: i64,
    pub created_by: String,
    pub created_at: i64,
    pub revoked: bool,
    /// Who it's for, as its maker wrote it (`""`: not said).
    pub label: String,
    /// Its visitors may leave notes on the preview's pages (as `guest:<name>`).
    pub notes: bool,
}

/// A webhook URL of a private preview (Vercel's bypass in a query parameter): one path, its
/// token in the URL (shown once), for a Stripe or GitHub webhook. It sets no cookie.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Webhook {
    /// `whk_…`
    pub id: String,
    /// The service it opens `path` of (the preview's first, when it was made).
    pub service: String,
    pub path: String,
    pub label: String,
    pub created_by: String,
    pub created_at: i64,
    pub revoked: bool,
    /// Requests it let in, and the last one's time.
    pub hits: i64,
    pub last_at: Option<i64>,
}

/// How much a preview's page changed between the screenshots of two heads.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VisualChange {
    /// The head of the screenshot before.
    pub since: String,
    /// The share of pixels that changed, in percent (two decimals).
    pub percent: f64,
    /// The same at a phone's width, when both screenshots had one.
    pub phone_percent: Option<f64>,
}

/// Another page of the first service (`checks.pages`): what went wrong while it loaded, how much
/// it changed since the screenshot at `since`, and how much it differs from the baseline's.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PageCheck {
    pub path: String,
    pub errors: u32,
    pub since: Option<String>,
    pub percent: Option<f64>,
    pub base_percent: Option<f64>,
    /// What its session found besides its picture (accessibility with SEO, broken links).
    pub a11y: Option<PageA11y>,
    pub links: Option<PageLinks>,
    /// Against main's page at the same path.
    pub against: Option<PageAgainst>,
    /// It moves by itself (two captures a second apart differ).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unstable: bool,
    /// A page state's or a flow checkpoint's step that found nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// A flow's checkpoint: the step of its flow its replay failed at (1 on), when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_at: Option<u32>,
    /// A flow's checkpoint taken on its second try, after its first failed on timing: how the
    /// first failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<crate::flows::FlowFailure>,
    /// A flow's checkpoint whose replay failed at a page that asked to sign in, signed out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signin: bool,
    /// A page state's slowest click or typing, to the next paint (ms): Interaction to Next
    /// Paint in the lab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_ms: Option<u32>,
    /// A story's interaction test (its `play` function), as Storybook ran it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<Play>,
    /// What a failed one threw (one line, masked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_error: Option<String>,
    /// The interaction or assertion it stopped at (`expect.toBeVisible`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_step: Option<String>,
    /// What its change against the baseline is ([`crate::visual::compare`]'s signature): pages
    /// with the same one changed the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_group: Option<String>,
    /// Why it wasn't compared with the baseline, when it has nothing there to be compared with
    /// that shows the same (a flow's checkpoint whose steps main hasn't replayed at the change's
    /// merge base): never under review for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_none: Option<String>,
    /// A flow's checkpoint not replayed at the screenshot's head (docs/previews.md, "The flows a
    /// change touches"): the head it was taken at, whose result it keeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_from: Option<String>,
}

/// What a page's session found besides its picture: the first page's checks, for another page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub struct PageReport {
    pub a11y: Option<PageA11y>,
    pub links: Option<PageLinks>,
    pub text: Option<String>,
    /// It moves by itself (two captures a second apart differ).
    #[serde(default)]
    pub unstable: bool,
    /// A page state's step that found nothing (`click #open: nothing matched`): the state was
    /// taken as it was then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// A flow's checkpoint whose replay failed (a step that couldn't run, an assertion that
    /// didn't hold, the page leaving the preview's origin): which of its flow's steps, 1 on.
    /// None where roll stopped it before a value to give (only `step` says that).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_at: Option<u32>,
    /// That failure was timing: a wait (an element, an assertion) or the flow's 20 s ran out while
    /// the page was still loading, as the browser saw it. Replayed once more; a step that can't
    /// run never is (docs/previews.md, "A flow that fails only on timing is replayed once more").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timing: bool,
    /// Its flow's first try failed on timing, so this checkpoint is its second try's: how the
    /// first failed. Without `step_at`, the flow passed on its second try (flaky).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<crate::flows::FlowFailure>,
    /// A flow's checkpoint: the hosts besides the page's own origin its page sent a write to
    /// (POST, PUT, PATCH, DELETE…) while it was taken, as the browser saw them (5 at most). A
    /// second try would send them again, outside the copies, so the flows aren't tried twice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent_elsewhere: Vec<String>,
    /// A flow's checkpoint whose replay failed: the page it failed on asked to sign in (a password
    /// field shown, or a 401 or 403 answered to the flow's page), as the browser saw it, on a run
    /// that wasn't signed in (roll drops it from a signed-in run's).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signin: bool,
    /// Its slowest step's time to the next paint (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_ms: Option<u32>,
    /// A story's interaction test (its `play` function), as Storybook ran it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<Play>,
    /// What a failed one threw, as Storybook's frame showed it (one line, the preview's code's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_error: Option<String>,
    /// The interaction or assertion it stopped at (`expect.toBeVisible`, `userEvent.click`), from
    /// Storybook's interactions log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_step: Option<String>,
    /// A flow's checkpoint: what it shows, as a digest of its flow's page and steps up to it
    /// ([`crate::flows::FlowRun::digest`]). Compared only with main's of the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
}

/// How a story's interaction test went (Chromatic's interaction tests): its `play` function ran
/// to its end, or it (or the story's render) threw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Play {
    Passed,
    Failed,
}

/// A page's checks against main's page at the same path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub struct PageAgainst {
    pub a11y_added: Option<u32>,
    pub links_added: Option<u32>,
    pub seo_added: Option<u32>,
    pub text: Option<TextDiff>,
    /// Main's same state's slowest step to the next paint (ms), when both timed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_ms: Option<u32>,
    /// Its interaction test fails where main's same story's passes: the change broke it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub play_broke: bool,
    /// A flow's checkpoint: how main's replay of the same steps went there (`None` inside: it
    /// passed), when main has one ([`crate::flows::FlowRun::digest`]), at the change's merge
    /// base or else at main's latest run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_main: Option<Option<crate::flows::FlowFailure>>,
}

impl PageReport {
    /// This page against main's at the same path, for whatever both read.
    pub fn against(&self, main: &PageReport) -> PageAgainst {
        PageAgainst {
            a11y_added: self.a11y.as_ref().zip(main.a11y.as_ref()).map(|(a, b)| a.added_since(b)),
            links_added: self.links.as_ref().zip(main.links.as_ref()).map(|(a, b)| a.added_since(b)),
            seo_added: self.a11y.as_ref().and_then(|a| a.seo.as_ref()).zip(main.a11y.as_ref().and_then(|a| a.seo.as_ref())).map(|(a, b)| a.added_since(b)),
            text: self.text.as_deref().zip(main.text.as_deref()).map(|(now, then)| crate::visual::text_diff(then, now)),
            step_ms: main.step_ms.filter(|_| self.step_ms.is_some()),
            play_broke: self.play == Some(Play::Failed) && main.play == Some(Play::Passed),
            flow_main: None,
        }
    }
}

/// A change's visual review (Chromatic's UI Review): `percent` is the most any of its pages
/// differs from the baseline's, at either width.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VisualReview {
    pub state: VisualState,
    pub branch: String,
    pub percent: f64,
    pub by: Option<String>,
    pub at: Option<i64>,
    /// The project's `visual_review` is `required`: a change waiting for one can't land in roll.
    pub required: bool,
    /// The head whose screenshots it's about: what an acceptance names (`seen`).
    pub head: String,
    /// Each page that differs from the baseline's, and who accepted it at this head (Chromatic
    /// reviews per snapshot): the change is accepted once every one of them is. With
    /// [`Self::untaken`], one more at [`UNTAKEN_STORIES`]: those stories, accepted as not taken.
    pub pages: Vec<PageReview>,
    /// Stories the change touched that the run at this head didn't take (past its 40, or out of
    /// its time): nobody saw them, so they're under review too (Chromatic captures every story).
    #[serde(skip_serializing_if = "is_zero")]
    pub untaken: u32,
    /// Refused: why (the latest refusal's, one line; `by` and `at` are its).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Each of the project's flows replayed at this head: passed, failed at a step (and its
    /// checkpoint then under review, in `pages`), broken on main, or stopped by roll.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<crate::flows::FlowResult>,
    /// The other engines the flows didn't replay in at this head, and why (Percy's "browser not
    /// captured"): said, never held.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines_missed: Vec<EngineMissed>,
}

/// Another engine than Chromium the flows didn't replay in at a head (on some service, in some
/// share), and why: best effort, so it holds nothing (docs/previews.md, "Best effort").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct EngineMissed {
    /// `firefox`, `webkit` or `webkit-phone`.
    pub engine: String,
    pub why: MissedWhy,
}

/// Why another engine's flows' run didn't come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissedWhy {
    /// A product couldn't make a copy of a branch for its run.
    Copies,
    /// Its browser's run broke (a crash, its time a run).
    Broke,
    /// The flows' stage of the screenshot run ran out of time before it ran or finished.
    OutOfTime,
    /// It came back with none of its checkpoints.
    NothingBack,
    /// The service's flows run on the preview's own data, which another engine would write into
    /// once more.
    OwnData,
}

impl MissedWhy {
    /// Plain words for the sheet, the comment and the activity.
    pub fn said(self) -> &'static str {
        match self {
            MissedWhy::Copies => "copies of the data couldn't be made for its run",
            MissedWhy::Broke => "its run broke",
            MissedWhy::OutOfTime => "the flows' 10 minutes ran out first",
            MissedWhy::NothingBack => "its run brought back none of its checkpoints",
            MissedWhy::OwnData => "the flows ran on the preview's own data, which another engine would write into again",
        }
    }
}

/// The runtime fact a screenshot run leaves: the other engines its flows didn't replay in, at its
/// head ([`EngineMissed`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub struct FlowsMissed {
    pub head: String,
    pub missed: Vec<EngineMissed>,
}

/// [`FlowsMissed`]'s name among a preview's runtime facts.
pub const FLOWS_MISSED: &str = "flows_missed";

/// Another change one of a preview's project's other repos runs at in it, in place of its usual
/// head (`@roll preview with acme/api#481`), followed as it's pushed until it lands or closes.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct With {
    /// The repo, as the project's canvas names it (the preview's services' `repo`).
    pub repo: String,
    /// The change (`chg_…`).
    pub change: String,
    /// The change's number in roll (its page there).
    pub number: i64,
    /// Its host's merge request's number, when it's one: what people call it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_request: Option<i64>,
    /// Its head as last followed: what that repo's services run.
    pub head: String,
    /// Where the change is shown (its merge request on its host, else its page in roll).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Who asked, and when (ms).
    pub by: String,
    pub at: i64,
}

impl With {
    /// `acme/api#481`: the change as people call it (its merge request's number where it's one).
    pub fn label(&self) -> String {
        format!("{}#{}", self.repo, self.merge_request.unwrap_or(self.number))
    }
}

/// [`With`]s' name among a preview's runtime facts: a list, one per repo.
pub const WITH: &str = "with";

/// The runtime fact a change's preview keeps of the branch its change is into, when that isn't
/// its repo's default branch ([`ports::ChangeInfo::base_branch`], kept as discovery reads it): a
/// plain string.
pub const BASE_BRANCH: &str = "base_branch";

/// The runtime fact a change's screenshot run leaves: the flows it didn't replay at its head
/// because none of their code is in the push ([`crate::flows::KeptWhy::NotItsCode`]; Chromium's),
/// and those it replayed because main's replay of them kept no coverage, its workers' doing
/// ([`crate::flows::FlowResult::replayed_why`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub struct FlowsKept {
    pub head: String,
    pub not_its_code: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub replayed: std::collections::BTreeMap<String, crate::coverage::Off>,
}

/// [`FlowsKept`]'s name among a preview's runtime facts.
pub const FLOWS_KEPT: &str = "flows_kept";

/// What a masked base's branch is named after (`pvbase-<rules>-<when>`): no preview's name starts so.
pub const MASK_BASE_PREFIX: &str = "pvbase-";

/// What a seeded base's branch is named after (`pvseed-<key>-<when>`, `seed.base`): no preview's
/// name starts so.
pub const SEED_BASE_PREFIX: &str = "pvseed-";

/// The visual review's entry for the stories a change touched that its run didn't take.
pub use code_control::model::UNTAKEN_STORIES;

/// One page of a visual review.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PageReview {
    /// `""`: the first page (at both widths); else another page's (`checks.pages`).
    pub path: String,
    /// How much it differs from the baseline's.
    pub percent: f64,
    pub by: Option<String>,
    pub at: Option<i64>,
    /// It moves by itself: the difference may be only that (`checks.hide` names what moves).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unstable: bool,
    /// Its change's group (Percy's grouped diffs): the pages it shares one with changed the
    /// same way, and are accepted together (`…/visual/accept {group}`). Only when another page
    /// shares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Refused at this head: by whom, when, why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Refusal>,
    /// A flow's checkpoint whose replay failed at this step, where main's same steps didn't:
    /// under review for that, whatever its picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<crate::flows::FlowFailure>,
}

/// A change's preview's sign-off (Chromatic's UI Review, of the preview as a whole): the people
/// named for it (the project's `sign_off_people` and those the change added), each asked once its
/// preview is up at a head, and `roll/sign-off` passing once every one asked has signed off there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SignOff {
    pub state: SignOffState,
    /// The project's `sign_off` is `required`: a change waiting for one can't land in roll.
    pub required: bool,
    /// The head it's about: what a sign-off names (`head`).
    pub head: String,
    /// Everyone named, in the order they were: the project's first.
    pub people: Vec<SignOffPerson>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignOffState {
    /// Its preview isn't up at this head yet: nobody was asked.
    Pending,
    /// Nobody named can sign off (the change's own author, or no longer one of the project's
    /// members who can open its previews): it waits for someone to be named.
    Nobody,
    /// Someone asked hasn't signed off at this head.
    Waiting,
    /// Everyone asked has.
    Signed,
}

/// One person named for a sign-off, by their roll handle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SignOffPerson {
    pub name: String,
    /// When they signed off at this head (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    /// Why they aren't asked: `author` (the change is theirs) or `gone` (no member of the project
    /// whose role opens its previews has that handle now).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_asked: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualState {
    /// Its pages look like the baseline's: nothing to review.
    Unchanged,
    /// They differ, and nobody has accepted them at this head.
    Changed,
    Accepted,
    /// Someone refused a page at this head (Chromatic's Deny): it fails until a new head, or
    /// until someone accepts that page.
    Refused,
}

/// A change's preview's recent GETs (and kept writes) replayed against main's preview (`POST
/// …/replay`), at a head.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct Replay {
    pub head: String,
    pub by: String,
    pub at: i64,
    /// `None` while it runs; then whether every request answered as main's did, and at least
    /// one was exercised (one both sides refused, 401 or 403, says nothing about the change).
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub requests: Vec<ReplayedRequest>,
    /// Why it couldn't (one line, masked): no preview of main, nothing served lately.
    #[serde(default)]
    pub error: Option<String>,
    /// Why it couldn't run on copies of both previews' data (one line, masked: a service on roll
    /// apps, a branch its product can't copy), so its GETs were asked of the previews as they
    /// serve and kept writes weren't replayed. `None` when it ran on copies.
    #[serde(default)]
    pub copies_error: Option<String>,
    /// How its sign-in went, where the project has one (`replay_login`, or `checks.login`, which
    /// a replay can't take). `None`: the project has none.
    #[serde(default)]
    pub sign_in: Option<ReplaySignIn>,
}

/// How a replay's sign-in went: whether both sides' runs signed in, and why not (one line,
/// masked). Never the session it made: that's gone with the replay.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ReplaySignIn {
    pub signed_in: bool,
    #[serde(default)]
    pub why: Option<String>,
}

/// One request asked of both previews: its status on each (0: no answer), and a JSON answer's
/// top-level fields main's has and this one hasn't (`removed`) or the other way (`added`).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ReplayedRequest {
    pub service: String,
    /// `GET`, or a write replayed on copies of both previews' data.
    #[serde(default = "get_method")]
    pub method: String,
    pub path: String,
    pub status: u16,
    pub main_status: u16,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub added: Vec<String>,
    /// It carried the session the replay's sign-in made, on both sides.
    #[serde(default)]
    pub signed_in: bool,
    /// Both sides ran it: `false` when both refused it (401 or 403), which is "not exercised",
    /// never "the same".
    #[serde(default = "yes")]
    pub exercised: bool,
}

fn get_method() -> String {
    "GET".into()
}

fn yes() -> bool {
    true
}

impl ReplayedRequest {
    /// It answers differently: another status, or fields main's answer has gone.
    pub fn differs(&self) -> bool {
        self.status != self.main_status || !self.removed.is_empty()
    }

    /// Whether these two answers ran the request at all: not when both refused it.
    pub fn exercised_by(status: u16, main_status: u16) -> bool {
        let refused = |s: u16| s == 401 || s == 403;
        !(refused(status) && refused(main_status))
    }
}

/// Main's code on a copy of a change's migrated data, at a head (pgroll's expand/contract,
/// tested): main's live builds on copies of the change's Postgres branches, its pages read there
/// and on main's preview.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct MainOnChange {
    pub head: String,
    pub at: i64,
    pub ms: i64,
    #[serde(default)]
    pub pages: Vec<MainOnChangePage>,
    /// Why it couldn't run (one line, masked): no preview of main, no build that can run on a
    /// copy, a branch that can't be copied.
    #[serde(default)]
    pub error: Option<String>,
}

/// One page main's code was asked for on the change's data (`status`) and on main's
/// (`main_status`); 0 is no answer.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct MainOnChangePage {
    pub service: String,
    pub path: String,
    pub status: u16,
    pub main_status: u16,
}

impl MainOnChangePage {
    /// It answers on main's data but fails on the change's (a 5xx, or no answer).
    pub fn broke(&self) -> bool {
        (1..500).contains(&self.main_status) && (self.status == 0 || self.status >= 500)
    }
}

/// A change's release run again on fresh branches of its Postgres parents, as they are now
/// (`POST …/rehearse`): its preview's data may be days old, production's isn't.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct Rehearsal {
    /// The head it's for.
    pub head: String,
    pub by: String,
    /// When it was asked for.
    pub at: i64,
    /// `None` while it waits for the next converge; then whether the release passed.
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub ms: Option<i64>,
    /// What it failed with (one line, masked).
    #[serde(default)]
    pub error: Option<String>,
}

/// A column whose rule shows more of it than its database does: the branch hides what both hide.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct MaskKept {
    /// `kind:parent`.
    pub resource: String,
    pub column: String,
}

/// A column a branch was masked with by default: it looks like people's data and its parent's
/// rules don't name it (`keep` leaves it as it is).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct MaskedByDefault {
    /// `kind:parent`.
    pub resource: String,
    pub column: String,
    pub why: String,
}

/// Another open change's preview whose schema changes touch the same tables as this one's.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct SchemaOverlap {
    pub preview: String,
    pub branch: String,
    /// The tables both change (`schema.table`).
    pub tables: Vec<String>,
}

/// Who refused a page of a visual review at its head, when, and why (one line).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Refusal {
    pub by: String,
    pub at: i64,
    pub reason: String,
}

/// How much a change's page differs from the default branch's (Chromatic's baseline).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BaseChange {
    pub branch: String,
    pub percent: f64,
    pub phone_percent: Option<f64>,
    /// The head of the branch it was compared at: where the change left it, when that one's
    /// screenshots were kept, else the latest.
    pub head: Option<String>,
    /// How long the branch's first page took to load there (Vercel's against production).
    pub load_ms: Option<u32>,
    /// Its largest contentful paint there.
    pub lcp_ms: Option<u32>,
    /// How many accessibility problems the change's first page has that the branch's didn't.
    pub a11y_added: Option<u32>,
    /// How many more errors and failed requests it had while it loaded than the branch's.
    pub errors_added: Option<u32>,
    /// Its first page's words against the branch's (lines added and removed).
    pub text: Option<TextDiff>,
    /// SEO problems its first page has that the branch's didn't.
    pub seo_added: Option<u32>,
    /// Broken links its first page has that the branch's didn't.
    pub links_added: Option<u32>,
    /// Its API's operations against the branch's (`checks.openapi`): added, and removed (what
    /// a caller of main's would find gone).
    pub api: Option<TextDiff>,
    /// What it breaks inside the operations both keep (`openapi::breaking`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_breaking: Vec<String>,
    /// Main's OpenAPI document was read and the change's wasn't (gone, broken, too big, too slow):
    /// nothing compared, said so rather than nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub api_unread: bool,
    /// Its endpoints' times against the branch's (`checks.endpoints`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<EndpointAgainst>,
}

/// The first page's own links that answered 4xx/5xx or nothing (`status` 0), of `checked`
/// (Netlify's link checker): paths only (a query can hold a token), from the page's session.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct PageLinks {
    pub checked: u32,
    pub broken: Vec<BrokenLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct BrokenLink {
    pub path: String,
    pub status: u16,
}

impl PageLinks {
    /// Cut to what's shown (a path 200 characters), once it's masked.
    pub fn cut(&mut self) {
        for b in &mut self.broken {
            cut(&mut b.path, 200);
        }
    }

    /// From what the browser wrote (its `links`), if it wrote that: printable paths, bounded.
    pub fn parse(json: &str) -> Option<PageLinks> {
        #[derive(serde::Deserialize)]
        struct Report {
            links: PageLinks,
        }
        let r = serde_json::from_str::<Report>(json.trim()).ok()?.links;
        let broken = r
            .broken
            .into_iter()
            .filter(|b| b.path.starts_with('/') && b.status < 1000)
            .map(|b| BrokenLink { path: b.path.chars().filter(|c| !c.is_control() && *c != '`').take(PAGE_WORDS_WIDE).collect(), status: b.status })
            .take(20)
            .collect();
        Some(PageLinks { checked: r.checked.min(50), broken })
    }

    /// Broken links this page has that `main`'s didn't (by path).
    pub fn added_since(&self, main: &PageLinks) -> u32 {
        self.broken.iter().filter(|b| !main.broken.iter().any(|m| m.path == b.path)).count() as u32
    }
}

/// A page's visible text against another's, by line (`visual::text_diff`): the page's own words,
/// shown as text only.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct TextDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub added_n: usize,
    pub removed_n: usize,
}

/// The visible text the screenshot's browser read off a page (`text` in what it wrote): one
/// printable line each, at most 400 lines of 200 characters.
pub fn page_text(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let t = v.get("text")?.as_str()?;
    let lines: Vec<String> = t
        .lines()
        .map(|l| l.chars().map(|c| if c.is_control() { ' ' } else { c }).take(PAGE_WORDS_WIDE).collect::<String>().trim().to_string())
        .filter(|l| !l.is_empty())
        .take(400)
        .collect();
    Some(lines.join("\n"))
}

/// A dynamic credential (roll secrets' lease) a start of a preview's service was given: renewed
/// while the service runs, revoked when it stops. Only the id is kept, never the credential.
#[derive(Clone, Debug, PartialEq)]
pub struct LeaseRow {
    pub preview: String,
    /// The service key it started (`web`, `web@<revision>`).
    pub service: String,
    pub lease: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// A browser check's state on a preview's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    /// Not run on this head's deployment yet.
    Pending,
    Passed,
    Failed,
}

/// One of production's browser checks, run on a preview's head (roll apps' `checks[].browser`).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct BrowserCheck {
    pub service: String,
    pub name: String,
    pub state: CheckState,
    /// What failed (the check's own words, made printable and cut).
    pub error: Option<String>,
    /// Where its failure's screenshot and Playwright trace are kept (roll apps': `GET
    /// /v1/apps/services/{service_id}/environments/{environment}/checks/{name}/screenshot` and
    /// `/trace`, `read` on that service), when they were.
    pub files: Option<BrowserCheckFiles>,
}

/// A roll apps service and environment a browser check's failure files are kept under.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct BrowserCheckFiles {
    pub service_id: String,
    pub environment: String,
}

/// The browser checks read for `head` (a runtime fact; a new head reads its own).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct BrowserChecks {
    pub head: String,
    pub checks: Vec<BrowserCheck>,
}

/// What the earlier pushes' own copies of a preview's data add up to.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Copies {
    pub count: usize,
    pub bytes: i64,
    pub usd_month: f64,
}

/// An earlier push of a change's service, still reachable at a URL of its own (asleep until
/// opened; on its own copy of the data where `own_data` names products).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pinned {
    pub service: String,
    /// The changeset it runs.
    pub revision: String,
    pub url: String,
    /// `url` with the access token, when one is needed.
    pub share_url: Option<String>,
    /// When it stopped being the latest.
    pub at: i64,
    /// The data products it has its own copy of (as its head left them); the rest it shares with
    /// the preview.
    pub own_data: Vec<Kind>,
}

/// An earlier push its preview no longer keeps ([`Preview::gone`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Gone {
    pub service: String,
    pub revision: String,
    /// When it stopped being kept.
    pub at: i64,
    /// It can start again ([`engine::Engine::start_push`]): a trusted preview's, of a service it
    /// still runs on roll's runtime (a roll apps build is roll apps' own).
    pub startable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceState {
    Pending,
    Deploying,
    Running,
    Sleeping,
    Failed,
}

impl ServiceState {
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceState::Pending => "pending",
            ServiceState::Deploying => "deploying",
            ServiceState::Running => "running",
            ServiceState::Sleeping => "sleeping",
            ServiceState::Failed => "failed",
        }
    }

    fn parse(s: &str) -> ServiceState {
        match s {
            "deploying" => ServiceState::Deploying,
            "running" => ServiceState::Running,
            "sleeping" => ServiceState::Sleeping,
            "failed" => ServiceState::Failed,
            _ => ServiceState::Pending,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Resource {
    pub kind: Kind,
    /// The resource in the project it branches.
    pub parent: String,
    /// The branch, once it exists.
    pub r#ref: Option<String>,
    pub mode: Mode,
    pub state: ResourceState,
    pub error: Option<String>,
    /// Bytes the branch owns (not its parent's).
    pub bytes: i64,
    /// What of the parent's data the preview's code gets.
    pub data: Data,
}

/// A message a preview's services sent, caught instead of delivered (`GET …/mail`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CaughtMail {
    pub id: String,
    pub at: i64,
    pub from: String,
    pub to: Vec<String>,
    pub subject: Option<String>,
    pub size: i64,
}

/// A data branch's connection, as the preview's services get it (`GET …/connect`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Connection {
    pub kind: Kind,
    /// The resource in the project it branches.
    pub parent: String,
    /// `DATABASE_URL`, `REDIS_URL`, …: the branch's own credentials.
    pub vars: std::collections::BTreeMap<String, String>,
}

/// A run of the project's `release` on a preview's data.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReleaseRun {
    /// The head it ran at.
    pub head: String,
    pub ms: i64,
    /// The run before's (the push before, or a reset's).
    pub before_ms: Option<i64>,
    /// The locks it held that make others wait (`SHARE` and stronger: writes wait; `ACCESS
    /// EXCLUSIVE`: reads too), the strongest per table and how long it was seen, as sampled every
    /// half second while it ran: what it holds on production as long (PlanetScale's safe
    /// migrations). At most 10.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<ReleaseLock>,
}

/// A table a release held a lock on that made others wait.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ReleaseLock {
    /// `schema.table` (`postgres:<ref>`'s, when the preview has several).
    pub table: String,
    /// Postgres's name for it: `AccessExclusiveLock`, `ExclusiveLock`, `ShareRowExclusiveLock`, `ShareLock`.
    pub mode: String,
    /// How long it was seen held (to the half second the samples are apart).
    pub ms: i64,
}

/// [`ReleaseRun::locks`] at a head (`release_locks`, a runtime fact).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct ReleaseLocksAt {
    pub head: String,
    pub locks: Vec<ReleaseLock>,
}

/// What of a parent's data a branch hands the preview's code: said wherever the branch is, so
/// production data never reaches a preview unnoticed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Data {
    /// None of its rows, objects or messages: structure only (`schema`), or a product whose
    /// branches never copy them (queues, tasks).
    None,
    /// Its data, masked (Postgres, NoSQL, search): by the project's rules, and every column that
    /// looks like people's data and has no rule, rules or not.
    Masked,
    /// Its data as it is: a product that can't mask, or nothing masked (every rule `keep`, and
    /// nothing else that looks like people's data).
    Real,
}

impl Data {
    /// A branch of a `kind` resource made in `mode`, with `masks` masked columns or fields (by
    /// rules or by default).
    pub fn of(kind: Kind, mode: Mode, masks: usize) -> Data {
        match (kind, mode) {
            (Kind::Queue | Kind::Tasks, _) | (_, Mode::Schema) => Data::None,
            (Kind::Postgres | Kind::Nosql | Kind::Search, _) if masks > 0 => Data::Masked,
            _ => Data::Real,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceState {
    Pending,
    Ready,
    Resetting,
    Failed,
    Deleting,
}

impl ResourceState {
    pub fn as_str(self) -> &'static str {
        match self {
            ResourceState::Pending => "pending",
            ResourceState::Ready => "ready",
            ResourceState::Resetting => "resetting",
            ResourceState::Failed => "failed",
            ResourceState::Deleting => "deleting",
        }
    }

    fn parse(s: &str) -> ResourceState {
        match s {
            "ready" => ResourceState::Ready,
            "resetting" => ResourceState::Resetting,
            "failed" => ResourceState::Failed,
            "deleting" => ResourceState::Deleting,
            _ => ResourceState::Pending,
        }
    }
}

/// Someone signed in to roll who opened a team-access preview ([`Store::visitors`]): their
/// handle, and when they were last in it (ms, as of their session's last recheck).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Visitor {
    pub who: String,
    pub last_at: i64,
}

/// A team visitor's session kept without a note ([`Store::sessions`]): who, which page, what the
/// page said went wrong (`error`, `request`, `rage`; none: a sample), how long it runs and its
/// size (ms; the cleaned recording's bytes), and when it was kept (ms). `link`: where roll's
/// dashboard opens its player (at a moment, in a project's list: its first error's), which only
/// those who read the preview's notes can follow ([`crate::Engine::session_link`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Session {
    pub id: String,
    pub by: String,
    pub service: String,
    pub path: String,
    pub why: Vec<String>,
    pub ms: i64,
    pub size: i64,
    pub at: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub link: String,
}

/// A kept session as a project's list shows it (`GET …/projects/{project}/sessions`): the
/// session, the preview it's on (its title, and what it previews), and what its timeline holds:
/// its first error's words, how many errors, console lines and requests. `outside`: a fork's
/// preview's (its page's path and errors are the fork's code's words).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProjectSession {
    #[serde(flatten)]
    pub session: Session,
    pub preview: String,
    pub title: String,
    pub change: Option<String>,
    pub branch: Option<String>,
    pub number: Option<i64>,
    pub github_pr: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub errors: usize,
    pub requests: usize,
    pub console: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Activity {
    pub at: i64,
    pub message: String,
}

/// A start's or a job's output a preview keeps (`GET …/logs`' `kept`; its lines at
/// `…/logs?head=&attempt=&service=|job=`): masked as its logs are, its end at most
/// [`store::KEPT_OUTPUT_BYTES`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeptOutput {
    /// The preview's head it ran at.
    pub head: String,
    /// The converge's attempt at that head (1 on; a retry after a failure is the next).
    pub attempt: i64,
    /// `service:<name>` (a start: the service's output until its container went), `release`,
    /// `seed`, `rehearsal` or `teardown`.
    pub what: String,
    /// When it was kept (its end), ms.
    pub at: i64,
    /// A start that came up, or a job that exited 0.
    pub ok: bool,
    /// Its start was cut (it holds the end of a longer output).
    pub cut: bool,
    pub chars: i64,
}

/// Whether `web@<tag>` runs on a copy of its preview's data (`main`: main's code on a change's
/// migrated data; `replay-<change's preview>`: replayed writes; [`FLOWS_RUN`]: the project's
/// flows), not an earlier push.
pub fn on_a_copy(tag: &str) -> bool {
    tag == "main" || shut_in(tag)
}

/// The tag of the run on a copy of the preview's data that a screenshot run's flows replay in
/// (`web@flows`; docs/previews.md, "On a copy of its data"): its first share's.
pub const FLOWS_RUN: &str = "flows";

/// The tag of a preview's `n`th flows' run ([`crate::flows::run_index`]: 0 on, `flows`, then
/// `flows-2` on), each on copies of its own, side by side.
pub fn flows_run(n: usize) -> String {
    if n == 0 { FLOWS_RUN.to_string() } else { format!("{FLOWS_RUN}-{}", n + 1) }
}

/// Whether `tag` is a flows' run's ([`flows_run`]).
pub fn is_flows_run(tag: &str) -> bool {
    tag == FLOWS_RUN || tag.strip_prefix("flows-").and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| (2..=crate::flows::RUN_TAGS).contains(&n) && tag == flows_run(n - 1))
}

/// Whether a run on a copy (`web@<tag>`) reaches nothing a write could act on outside its copy: a
/// replay's and the flows' (no egress, no crons, mail caught, none of the services' URLs).
pub fn shut_in(tag: &str) -> bool {
    is_flows_run(tag) || tag.starts_with("replay-")
}

/// The name every branch of a preview has (on its parent): the idempotency key of branching.
pub fn branch_name(preview_id: &str) -> String {
    format!("pv-{}", preview_id.trim_start_matches("pv_"))
}

/// `pv_` and 12 random characters of lowercase base32.
pub fn new_id() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = [0u8; 12];
    roll_crypto::random(&mut b);
    let suffix: String = b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect();
    format!("pv_{suffix}")
}

/// `s` as a DNS label piece: lowercase `[a-z0-9-]`, runs of anything else as one `-`, no `-` at
/// either end, at most `max` characters.
pub fn label_part(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out: String = out.chars().take(max).collect();
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {

    use super::*;

    /// A value a cut splits (its start left at the end of a line, or of the text) never shows;
    /// whole ones are masked anywhere, and text that only looks a little like one is kept.
    #[test]
    fn a_value_cut_in_two_never_shows_its_start() {
        let values = ["sk_test_51Hx9abc".to_string(), "line-one\nline-two".to_string()];
        let cut = format!("{}sk_test_5", "x".repeat(20));
        assert_eq!(mask_cut(&cut, &values), format!("{}***", "x".repeat(20)));
        assert_eq!(mask_cut("key sk_test_51Hx9abc ok\nthen sk_te\nline-tw", &values), "key *** ok\nthen sk_te\n***");
        assert_eq!(mask_cut("é sk_test_51H", &values), "é ***", "cut on a character's boundary");
        assert_eq!(mask_cut("nothing secret", &values), "nothing secret");
    }

    #[test]
    fn labels_are_dns_safe() {
        assert_eq!(label_part("Feat/Login_page!!", 63), "feat-login-page");
        assert_eq!(label_part("--x--", 63), "x");
        assert_eq!(label_part("abcdef", 4), "abcd");
        assert_eq!(label_part("ab-cd", 3), "ab");
        assert_eq!(branch_name("pv_abc"), "pv-abc");
    }
}

#[cfg(test)]
mod contract {
    /// Fields `src`'s `pub struct <name>` serializes (not `#[serde(skip)]`) that docs/previews.md's
    /// `type <name> = { … }` doesn't name.
    fn undocumented<'a>(src: &'a str, name: &str) -> Vec<&'a str> {
        let doc = include_str!("../../../docs/previews.md");
        let s = &src[src.find(&format!("pub struct {name} {{")).unwrap()..];
        let s = &s[..s.find("\n}\n").unwrap()];
        let shape = &doc[doc.find(&format!("type {name} = {{")).unwrap()..];
        let shape = &shape[..shape.find("\n};").unwrap()];
        let (mut skipped, mut missing) = (false, Vec::new());
        for line in s.lines().map(str::trim) {
            if line.starts_with("#[serde(skip)]") {
                skipped = true;
            } else if let Some(name) = line.strip_prefix("pub ").filter(|r| !r.starts_with("struct ")).and_then(|r| r.split(':').next()) {
                if !skipped && !shape.contains(&format!(" {name}:")) && !shape.contains(&format!(" {name}?:")) {
                    missing.push(name);
                }
                skipped = false;
            }
        }
        missing
    }

    /// docs/previews.md's `Preview` and `Settings` (the API's contract with every client) name
    /// each field the record and the rules answer: the shapes had fallen 23 fields behind.
    #[test]
    fn the_documented_shapes_name_every_field_they_answer() {
        assert_eq!(undocumented(include_str!("lib.rs"), "Preview"), Vec::<&str>::new(), "docs/previews.md's Preview");
        assert_eq!(undocumented(include_str!("settings.rs"), "Settings"), Vec::<&str>::new(), "docs/previews.md's Settings");
    }
}
