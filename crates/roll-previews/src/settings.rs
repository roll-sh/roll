//! A project's preview rules (docs/previews.md, `Settings`). Stored as JSON per project; a
//! project without a row has the defaults, previews off.

use crate::{Error, Kind, Mode, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_ENV: usize = 200;
pub const MAX_BRANCH_GLOBS: usize = 50;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    /// Globs on a change's branch (`*` for every branch). A change with no branch name (made in
    /// roll) counts as `*`.
    pub branches: Vec<String>,
    /// Previews for draft changes too.
    pub drafts: bool,
    /// Only changes whose title asks (`[preview]`) get one (Render's manual mode).
    pub manual: bool,
    /// Gitignore-style patterns (CODEOWNERS'): a change gets a preview only when it touches a path
    /// one matches (empty: any path) …
    pub paths: Vec<String>,
    /// … that none of these match (empty: none ignored). A change's paths are everything since
    /// its merge base with the default branch.
    pub ignore_paths: Vec<String>,
    /// Globs on a change's author (a pull request's GitHub login: `dependabot[bot]`, `*[bot]`):
    /// a change by one gets no preview unless its title or a label asks (Netlify's and Vercel's
    /// ignored builds for dependency bots). Empty: everyone's.
    pub skip_authors: Vec<String>,
    /// `"<kind>:<ref>"` → `branch`, `schema`, `subset` (Postgres) or `skip`; resources not
    /// listed get `data` (`branch` or `schema`).
    pub resources: BTreeMap<String, ResourceRule>,
    pub data: Mode,
    /// Re-branch every resource from its parent this often (0: never).
    pub reset_every_hours: u32,
    pub sleep_after_s: u32,
    pub ttl_hours: u32,
    pub max_previews: u32,
    pub max_bytes: u64,
    /// What the project's previews may cost in a month, in USD (0: no cap). Once they've cost
    /// that this month, new previews wait (`queued`) and the running ones carry on.
    pub max_usd_month: f64,
    /// What reaching `max_usd_month` does besides that (docs/previews.md, "A budget that stops
    /// spending"): `notify` tells the project, `sleep` also puts its running previews to sleep and
    /// stops its optional runs until the budget is raised or the month ends.
    pub budget_action: BudgetAction,
    pub secrets: SecretsRule,
    pub env: BTreeMap<String, String>,
    /// Variables for a family of branches (Vercel's per-branch preview variables): a branch glob
    /// → `{name: value}`, over `env` and under a preview's own. Every glob that matches a
    /// preview's branch applies, in the globs' order.
    pub env_for: BTreeMap<String, BTreeMap<String, String>>,
    /// What's posted to the change's pull request: a comment, a commit status, a deployment.
    pub github: GithubRule,
    /// The screenshot runs and what they check (pages, budgets, states, browsers, flows' engines,
    /// the app's sign-ins), on every host a change comes from.
    pub checks: ChecksRule,
    /// Who may open a preview's URLs: `link` (default) needs the preview's link, which carries
    /// its access token once and then a cookie; `team` is people signed in to roll who may open
    /// the project (`visit.rs`), and the link's token lets nobody in; `public` is anyone who can
    /// reach the domain. Share links and the CI bypass work under `link` and `team`.
    pub access: Access,
    /// Chromatic's UI Review, with screenshots on: `check` gives a change a visual review (the
    /// `roll/visual` commit status), pending while its pages differ from the baseline's and
    /// nobody has accepted them at that head; `required` also keeps it from landing in roll.
    pub visual_review: VisualReviewRule,
    /// Lighthouse CI's budgets and Sentry's regression gates for what the preview ran: `check`
    /// posts `roll/regressions`, failing while the change has routes slower than main's preview or
    /// errors main's doesn't have (`slower_routes`, `new_errors`); `required` also keeps it from
    /// landing in roll until they're gone or someone other than its author accepts them.
    pub regressions: RegressionsRule,
    /// Production's browser checks on each preview head (roll apps' `checks[].browser`): `report`
    /// (the default) shows them; `check` also posts `roll/browser-checks`, pending while they run
    /// and failing while one fails; `required` also keeps the change from landing in roll until
    /// they pass at its head.
    pub browser_checks: BrowserChecksRule,
    /// Notes left on a change's preview's pages (Vercel's check for unresolved comments): `check`
    /// posts `roll/notes` on the change's head, pending while any is open and passing once every
    /// one is resolved; `required` also keeps the change from landing in roll until then. Every
    /// open note counts, the team's and guests' (a share link's, a fork's preview's) alike.
    pub notes: NotesRule,
    /// A sign-off from the people named (Chromatic's UI Review, of the preview as a whole;
    /// docs/previews.md, "A sign-off from the people you name"): `check` asks each of
    /// `sign_off_people` to sign off on a change's preview at its head and posts `roll/sign-off`,
    /// pending until every one asked has; `required` also keeps the change from landing in roll
    /// until then. A new head asks again.
    pub sign_off: SignOffRule,
    /// Who signs off: roll handles of the project's members whose own role opens its previews
    /// (checked when they're named), at most [`MAX_SIGN_OFF_PEOPLE`]. A change can add to them
    /// (`@roll preview sign-off @handle`), never take one away.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sign_off_people: Vec<String>,
    /// `catch` (the default): services send mail to roll's catcher (`SMTP_*` are roll's, mail
    /// providers' API keys are removed), listed on the preview, never delivered; `deliver`: the
    /// project's own mail settings reach previews.
    #[serde(default)]
    pub mail: MailRule,
    /// Its `roll.toml` services get the OpenTelemetry SDK's variables, so an app with an SDK sends
    /// its spans to the preview (the sheet's traces). Off by default: they're a preview's code's
    /// words, kept a few hours.
    #[serde(default)]
    pub traces: bool,
    /// What its services' code may reach (docs/previews.md, "Egress"): `open` (the default)
    /// anything; `roll` only roll's own products, on a Docker network with no route out.
    #[serde(default)]
    pub egress: EgressRule,
    /// With `egress: "roll"`, the hosts outside roll its code may still reach (`api.stripe.com`,
    /// `*.sentry.io`), through a proxy on the preview's network that refuses anything else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress_hosts: Vec<String>,
    /// What a fork's preview (an untrusted head a writer approved to run) may reach when `egress`
    /// is `open`: `roll` (the default) holds it to roll's products and `egress_hosts`, since an
    /// approval is to run its code, not a read of it for what it sends out; `open` lets it reach
    /// what the project's own previews do.
    pub egress_forks: EgressRule,
    /// What a fork's preview's data is: `schema` (the default) its branches' structure without
    /// rows, whatever the project's own previews get, so what masks miss never reaches a fork's
    /// code (a kind that can't be structure-only is left out); `same` what the project's own get.
    pub data_forks: DataForks,
    /// Branch the data as of a point in time (Neon's time-travel branches), where the product
    /// keeps history: `-24h` (`-30m`, `-7d`) before each branching or reset, or an RFC 3339 time;
    /// at most 30 days back. Products without history branch as of now and say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_at: Option<String>,
    /// A feedback button on the pages of people who came in through roll (link access, or a team
    /// session): it pins a note to an element and posts it on the change, from roll.
    pub feedback: bool,
    /// Session replays kept without a note (docs/previews.md, "Sessions kept without a note"): a
    /// team-access visitor's last minute on a page where something went wrong (an error, a failed
    /// request, a rage click), and a small sample of the rest, kept `days`. Off by default.
    pub sessions: SessionsRule,
    /// Session replays (a note's and a kept session) keep what `<canvas>` elements draw, as small
    /// pictures (PostHog's and rrweb's canvas capture, opt-in there too). Off by default: a
    /// canvas plays as an empty box, because a signature pad, a drawing or a chart of someone's
    /// data is theirs. Read when a recording is kept: its page never decides.
    pub replay_canvas: bool,
    /// Mail about notes (Vercel's comment notifications): a new note to the change's author, a
    /// reply or a resolve to the note's author, each to their own address while they may open
    /// the project's previews. Not to guests, nor to whoever wrote it.
    pub note_mail: bool,
    /// Feature flags a reviewer sets for their own view from that button's toolbar (Vercel's
    /// Flags Explorer): each a name and its options, at most [`MAX_FLAGS`]. The choice reaches the
    /// services as the `x-roll-flags` header (`name=value`, comma-joined), only what this rule
    /// names, never as the cookie it's kept in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<FlagRule>,
    /// Who a trusted preview's own services may have roll's word for (Vercel's OIDC federation):
    /// clouds' relying parties (`sts.amazonaws.com`, a GCP pool provider), at most 5. Each service
    /// gets `ROLL_OIDC_URL` and `ROLL_OIDC_AUDIENCE` (the first); a token's `sub` is
    /// `roll-previews:<project>:<preview>:<service>`. Empty: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oidc_audiences: Vec<String>,
    /// CI that opens the project's private previews by its own OIDC token (Vercel's Trusted
    /// Sources), instead of the bypass secret: a request whose `x-roll-preview-oidc` header holds
    /// a token one of these takes, verified by roll-oidc, gets in as the secret's does. Never on a
    /// fork's preview. At most [`MAX_BYPASS_ISSUERS`]. Empty: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bypass_issuers: Vec<BypassIssuer>,
    /// Where a trusted preview's app takes a provider's OAuth answer on its own host, after roll's
    /// stable callback hands it on (docs/previews.md, "OAuth callbacks"), for a provider
    /// `oauth_callback_paths` doesn't name. None: Auth.js's path for a well-known provider
    /// ([`crate::oauth::WELL_KNOWN`]), else [`crate::oauth::DEFAULT_APP_PATH`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_callback_path: Option<String>,
    /// The app's callback path by the provider's authorize host (`"github.com"` →
    /// `"/auth/github/callback"`), over `oauth_callback_path` and the well-known defaults, at most
    /// [`crate::oauth::MAX_APP_PATHS`]. A host named here may also be started from the browser
    /// ([`crate::oauth::START_PATH`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub oauth_callback_paths: BTreeMap<String, String>,
    /// Wake the change's services as soon as a new head is deployed, so the first visit (often
    /// the pull request comment's link) doesn't wait for a cold start.
    pub warm: bool,
    /// Scheduled work runs in previews too: roll apps' cron services and services' scheduled
    /// commands and calls. Off (the default): deployed, but the schedule doesn't fire (roll apps'
    /// `scheduled: false`), so a preview nobody looks at runs no jobs, and a nightly digest doesn't
    /// mail anyone from its data.
    pub crons: bool,
    /// A command run once on the preview's fresh data (after branching, and after each reset)
    /// before its services deploy: anonymise, migrate, load fixtures.
    pub seed: Option<Seed>,
    /// A command run at each new head of the change (after the seed, before services deploy,
    /// and again after a reset): migrations, Heroku's release phase. A failure fails the preview,
    /// and its services stay on what they ran.
    pub release: Option<Seed>,
    /// When a change is queued to land in roll code, its release is rehearsed on its Postgres
    /// parents as they are now (`POST …/rehearse`, asked by roll at that head; off by default:
    /// each is a fresh branch, its masking and a release run).
    pub rehearse_when_queued: bool,
    /// `POST …/replay` asked by roll itself, once at each head of a trusted change that isn't low
    /// risk (roll code's receipt: nothing checks some of it, it removes tests, it touches a
    /// protected path…). On by default: it needs nothing written, and each is one short run.
    pub replay_auto: bool,
    /// Trusted previews' writes (POST, PUT, PATCH, DELETE) to services on roll's runtime kept with
    /// their bodies (sealed, bounded), so `POST …/replay` replays them on fresh copies of both
    /// previews' data (off by default: a body can hold what a visitor typed).
    pub replay_writes: bool,
    /// The app's sign-in a replay sends first, once to each side's run on its copy (Speedscale's
    /// token transforms, Signadot's SmartTests run as a test user): one request, its JSON body's
    /// `$NAME`s from the preview's own environment, as `checks.login`'s are. Its requests then
    /// carry the session that answer made. `checks.login` is browser steps, which a replay
    /// doesn't take: it needs this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_login: Option<ReplayLogin>,
    /// The release checked at each head (PlanetScale's deploy requests, pgroll's expand/contract):
    /// `check` rehearses it on the parents as they are now at every head of a change (not only
    /// when it's queued), beside main's code on its migrated data; `required` also keeps the
    /// change from landing in roll until, at its head, the rehearsal passed and main's code
    /// didn't break on the migrated data. Needs a `release`.
    pub release_checks: ReleaseChecksRule,
    /// A command run once when the preview is deleted, before its services, secrets environment
    /// and branches go (Heroku's `pr-predestroy`): what its code made outside roll (a test-mode
    /// webhook, an OAuth redirect URI, a DNS record) cleaned up with the preview's own variables.
    /// Only at a head the preview ran; a failure is logged and the deletion goes on. A crash
    /// during it runs it again: it should be safe to repeat.
    pub teardown: Option<Seed>,
    /// Column masks for NoSQL branches: `"nosql:<ref>"` → `{"keyspace.table.column": "mask_inner(1, 1)"}`
    /// (Cassandra 5's mask functions). Merged onto what the branch inherits from its parent,
    /// whenever it's made or reset: the preview reads masked values, the parent is untouched.
    pub masking: BTreeMap<String, BTreeMap<String, String>>,
    /// Which rows a `subset` resource's branches keep: `"postgres:<ref>"` → its rules. A
    /// `subset` resource without an entry keeps [`SubsetRule::default`]'s.
    pub subset: BTreeMap<String, SubsetRule>,
    /// Keys the database doesn't declare (an ORM's, with no foreign key constraint: Tonic's and
    /// Neosync's virtual foreign keys): `"postgres:<ref>"` → its relations, at most
    /// [`MAX_RELATIONS`]. A subset follows each as it follows a foreign key, and masking carries a
    /// key's rule along each as along a foreign key `ON UPDATE NO ACTION`.
    pub relations: BTreeMap<String, Vec<Relation>>,
    /// Where a preview's database comes from when it isn't roll's Postgres (docs/previews.md, "A
    /// database that isn't roll's"): a branch of the project's own Neon project per preview, made
    /// with its API key in roll secrets. `None`: roll's own Postgres resources only.
    pub database: Option<Database>,
}

/// An outside provider's database a preview gets a branch of ([`Settings::database`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    pub provider: DatabaseProvider,
    /// The provider's project id (Neon's `project_id`, `wispy-pond-12345678`).
    pub project: String,
    /// The branch each preview's is made from (Neon's branch id, `br-…`); none: the project's
    /// default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The provider's API key, as a reference into the project's roll secrets (`roll://ENV/KEY`):
    /// read by roll as whoever wrote it into the rules, for roll's own calls to the provider only.
    /// Never a service's variable, a log line or an error.
    pub key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseProvider {
    Neon,
}

/// The scope of [`Database::key`] among a project's references (`env_refs`), its name `key`.
pub const DATABASE_SCOPE: &str = "database";

impl Database {
    /// The kind its branches are and the parent they're recorded under (`<project>` or
    /// `<project>/<branch>`).
    pub fn resource(&self) -> (Kind, String) {
        let parent = match &self.parent {
            Some(b) => format!("{}/{b}", self.project),
            None => self.project.clone(),
        };
        (Kind::Neon, parent)
    }

    fn check(&self) -> std::result::Result<(), String> {
        // Ids as Neon makes them: they go into the API's paths, so nothing that could change one.
        let id = |s: &str| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !s.starts_with('-');
        if !id(&self.project) {
            return Err(format!("database.project: {:?} isn't a Neon project id (lowercase letters, digits and -)", self.project));
        }
        if let Some(b) = &self.parent
            && !(b.starts_with("br-") && id(b))
        {
            return Err(format!("database.parent: {b:?} isn't a Neon branch id (br-…); leave it out for the project's default branch"));
        }
        if !is_reference(&self.key) {
            return Err("database.key: the provider's API key goes in roll secrets: name it as roll://ENV/KEY, never the key itself".into());
        }
        check_reference(&self.key).map_err(|e| format!("database.key: {e}"))
    }
}

/// A relation the database doesn't declare ([`Settings::relations`]): `from`'s columns hold
/// values of `to`'s, pair by pair, as a foreign key's would. Each side is
/// `"schema.table(column[, column…])"`, named as Postgres stores them (no quotes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relation {
    /// The referencing columns.
    pub from: String,
    /// The key they reference.
    pub to: String,
}

/// One side of a [`Relation`], read: its table (`schema.table`) and columns.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RelationSide {
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
}

impl RelationSide {
    /// `schema.table`, as subset rules name a table.
    pub fn name(&self) -> String {
        format!("{}.{}", self.schema, self.table)
    }
}

impl std::fmt::Display for RelationSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}({})", self.schema, self.table, self.columns.join(", "))
    }
}

/// The most relations one resource declares.
pub const MAX_RELATIONS: usize = 100;

impl Settings {
    /// `key`'s relations (`"postgres:<ref>"`), none where it has none.
    pub fn relations_of(&self, key: &str) -> &[Relation] {
        self.relations.get(key).map_or(&[], Vec::as_slice)
    }
}

impl Relation {
    /// Its sides, `(from, to)`, or why it isn't one.
    pub fn sides(&self) -> std::result::Result<(RelationSide, RelationSide), String> {
        let (from, to) = (relation_side(&self.from)?, relation_side(&self.to)?);
        if from.columns.len() != to.columns.len() {
            return Err(format!("{self}: {} column(s) reference {} column(s): a relation pairs them one to one", from.columns.len(), to.columns.len()));
        }
        if from == to {
            return Err(format!("{self}: its columns reference themselves"));
        }
        Ok((from, to))
    }
}

impl std::fmt::Display for Relation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} → {}", self.from.trim(), self.to.trim())
    }
}

/// `"schema.table(column[, column…])"`: Postgres's names as stored (at most 63 bytes each, none
/// holding `.`, `(`, `)`, `,` or `"`), 1 to 32 columns (an index's most), none twice.
fn relation_side(text: &str) -> std::result::Result<RelationSide, String> {
    let bad = || format!("{text:?} isn't \"schema.table(column[, column…])\"");
    let name = |n: &str| (1..=63).contains(&n.len()) && !n.contains(['.', '(', ')', ',', '"']) && !n.chars().any(char::is_control) && n.trim() == n;
    let text = text.trim();
    let (table, columns) = text.strip_suffix(')').and_then(|t| t.split_once('(')).ok_or_else(bad)?;
    let (schema, table) = table.trim().split_once('.').ok_or_else(bad)?;
    let columns: Vec<String> = columns.split(',').map(|c| c.trim().to_string()).collect();
    if !name(schema) || !name(table) || !columns.iter().all(|c| name(c)) || columns.len() > 32 {
        return Err(bad());
    }
    if let Some(twice) = columns.iter().enumerate().find_map(|(i, c)| columns[..i].contains(c).then_some(c)) {
        return Err(format!("{text}: {twice} is there twice"));
    }
    Ok(RelationSide { schema: schema.into(), table: table.into(), columns })
}

/// The rows a Postgres branch made in `subset` mode keeps (Tonic's and Neosync's subsetting):
/// each table's own share, then every row a kept row references (its foreign keys' parents,
/// up to the roots), and for each table in `children` its rows that reference a row of the
/// tables named there kept for its own sake. Every foreign key holds in the result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubsetRule {
    /// The share of a table without a rule in `tables`, in percent (10): rows picked at random.
    pub percent: f64,
    /// `"schema.table"` → `all`, `none`, a share (`"5%"`) or `"where <condition>"` (SQL over the
    /// table's columns, run on the parent as a role that can only read).
    pub tables: BTreeMap<String, String>,
    /// `"schema.table"` → the tables whose kept rows bring its rows that reference them: an
    /// order's items with the order (`{"public.order_items": ["public.orders"]}`, not with every
    /// product kept). Without a rule in `tables` such a table has no share of its own. Followed
    /// only from rows kept for their own sake (a table's share, or a child of one), never from a
    /// row kept because something references it.
    pub children: BTreeMap<String, Vec<String>>,
}

impl Default for SubsetRule {
    fn default() -> Self {
        SubsetRule { percent: 10.0, tables: BTreeMap::new(), children: BTreeMap::new() }
    }
}

/// A table's own share of rows in a subset ([`SubsetRule::tables`]).
#[derive(Clone, Debug, PartialEq)]
pub enum TableRule {
    All,
    /// This share of its rows, in percent (0: only the rows other kept rows need).
    Percent(f64),
    /// The rows this SQL condition holds for.
    Where(String),
}

/// The most rules and children one subset names.
pub const MAX_SUBSET_TABLES: usize = 500;

impl SubsetRule {
    /// `table`'s rule (`schema.table`): its own, else the default share.
    pub fn table(&self, table: &str) -> TableRule {
        self.tables.get(table).and_then(|r| parse_table_rule(r).ok()).unwrap_or(TableRule::Percent(self.percent))
    }

    /// Whether the rules are well formed (a draft's, before it's saved): why not.
    pub fn check(&self) -> std::result::Result<(), String> {
        if !self.percent.is_finite() || !(0.0..=100.0).contains(&self.percent) {
            return Err("percent: 0 to 100".into());
        }
        if self.tables.len() > MAX_SUBSET_TABLES || self.children.len() > MAX_SUBSET_TABLES {
            return Err(format!("at most {MAX_SUBSET_TABLES} tables and {MAX_SUBSET_TABLES} children"));
        }
        let named = |t: &str| t.len() <= 200 && t.split('.').count() == 2 && !t.split('.').any(str::is_empty);
        for (table, rule) in &self.tables {
            if !named(table) {
                return Err(format!("tables: {table:?} isn't \"schema.table\""));
            }
            parse_table_rule(rule).map_err(|e| format!("tables: {table}: {e}"))?;
        }
        for (child, parents) in &self.children {
            if !named(child) {
                return Err(format!("children: {child:?} isn't \"schema.table\""));
            }
            if parents.is_empty() || parents.len() > 50 {
                return Err(format!("children: {child}: 1 to 50 tables it comes with"));
            }
            for (i, p) in parents.iter().enumerate() {
                if !named(p) {
                    return Err(format!("children: {child}: {p:?} isn't \"schema.table\""));
                }
                if parents[..i].contains(p) {
                    return Err(format!("children: {child}: {p} is there twice"));
                }
            }
        }
        Ok(())
    }
}

/// A table's rule as [`SubsetRule::tables`] writes it.
pub fn parse_table_rule(rule: &str) -> std::result::Result<TableRule, String> {
    let rule = rule.trim();
    let bad = || format!("{rule:?} isn't all, none, a share (\"5%\") or \"where <condition>\"");
    if rule == "all" {
        return Ok(TableRule::All);
    }
    if rule == "none" {
        return Ok(TableRule::Percent(0.0));
    }
    if let Some(n) = rule.strip_suffix('%') {
        let n: f64 = n.trim().parse().map_err(|_| bad())?;
        return if n.is_finite() && (0.0..=100.0).contains(&n) { Ok(TableRule::Percent(n)) } else { Err("a share is 0% to 100%".into()) };
    }
    let Some(cond) = rule.get(..6).filter(|w| w.eq_ignore_ascii_case("where ")).map(|_| rule[6..].trim()) else { return Err(bad()) };
    // One condition: a statement it ended would never run (one statement goes to Postgres), but
    // it's said here rather than there.
    if cond.is_empty() || cond.len() > 2000 || cond.contains([';', '\0']) {
        return Err("a where condition is 1 to 2000 characters of SQL, with no ;".into());
    }
    Ok(TableRule::Where(cond.to_string()))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    /// The container image it runs in (`postgres:18-alpine`, `node:22`).
    pub image: String,
    /// Run as `sh -c <run>` in the change's tree, with the branches' variables.
    pub run: String,
    #[serde(default = "seed_timeout")]
    pub timeout_s: u32,
    #[serde(default = "seed_memory")]
    pub memory_mb: u32,
    /// The seed's only (`seed.base`, Neon's and Supabase's seeded parents): run once into a
    /// seeded base of the preview's data, which every preview whose seed inputs match branches
    /// copy-on-write instead of running it (docs/previews.md, "Seeded once, branched many").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base: bool,
    /// The seed's only: the files it reads (paths in the repo, at most [`MAX_SEED_INPUTS`]), what
    /// its seeded base is keyed by with its `image` and `run`. Empty: the repo's `roll.toml`
    /// `[preview]` section instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
}

/// The most files a seed names as its inputs (`seed.inputs`).
pub const MAX_SEED_INPUTS: usize = 32;

fn seed_timeout() -> u32 {
    600
}

fn seed_memory() -> u32 {
    1024
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailRule {
    #[default]
    Catch,
    Deliver,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DataForks {
    #[default]
    Schema,
    Same,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EgressRule {
    #[default]
    Open,
    Roll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserChecksRule {
    #[default]
    Report,
    Check,
    Required,
}

/// What a project's previews do once the month's budget (`max_usd_month`) is spent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BudgetAction {
    /// The project is told, new previews wait, the running ones carry on.
    #[default]
    Notify,
    /// And the running ones go to sleep, and the optional runs (flows, other browsers' runs,
    /// `warm`) stop, until the budget is raised or the month ends.
    Sleep,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegressionsRule {
    #[default]
    Off,
    Check,
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChecksRule {
    #[default]
    Off,
    Check,
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotesRule {
    #[default]
    Off,
    Check,
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignOffRule {
    #[default]
    Off,
    Check,
    Required,
}

/// The most people a project, or a change on top of it, names to sign off.
pub const MAX_SIGN_OFF_PEOPLE: usize = 10;

/// A roll handle as a sign-off names it: without its `@`, in lower case. `None`: not a handle
/// (1 to 39 of `a-z`, `0-9`, `-` and `_`).
pub fn sign_off_handle(raw: &str) -> Option<String> {
    let h = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    ((1..=39).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')).then_some(h)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VisualReviewRule {
    #[default]
    Off,
    Check,
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    #[default]
    Link,
    Team,
    Public,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceRule {
    Branch,
    Schema,
    Subset,
    Skip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionsRule {
    /// Keep team visitors' sessions where something went wrong (false).
    pub on: bool,
    /// How long a kept session stays: 1 to [`SESSION_DAYS_MAX`] days (3).
    pub days: u32,
}

/// The longest a project keeps a session.
pub const SESSION_DAYS_MAX: u32 = 14;

impl Default for SessionsRule {
    fn default() -> Self {
        SessionsRule { on: false, days: 3 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecretsRule {
    pub base: String,
    pub allow_production: bool,
}

/// What's posted to a change's pull request on GitHub (and the hosts that take the same).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GithubRule {
    pub comment: bool,
    pub status: bool,
    pub deployment: bool,
}

/// The visual and check rules (docs/previews.md, "Checks"): what a preview's screenshot runs take,
/// time and compare, and the app's sign-ins for them. They're roll's own checks, whichever host
/// the change is on (roll code, GitHub, GitLab…). Until 2026-12 they were `github`'s keys, which
/// are still read as these ([`upgrade`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChecksRule {
    /// A screenshot of the first service at each new head (it wakes the service once per push).
    #[serde(default)]
    pub screenshot: bool,
    /// With screenshots on: keep a preview of the default branch (Chromatic's baseline) while
    /// the project has a change preview, so each change is compared with it. It follows the
    /// branch, sleeps between screenshots and holds no slot.
    #[serde(default = "yes")]
    pub baseline: bool,
    /// More of the first service's pages to take with `/` (Percy's snapshot list): paths, at most
    /// [`MAX_PAGES`], each compared with its own screenshot before and with the baseline's.
    #[serde(default)]
    pub pages: Vec<String>,
    /// CSS selectors blanked before each screenshot (Percy's `percyCSS`): a clock, an ad, a
    /// random avatar, so they don't count as a change. Their box stays.
    #[serde(default)]
    pub hide: Vec<String>,
    /// How slow and heavy the first page may get (Lighthouse budgets): over it, the `roll/speed`
    /// commit status fails. 0 is no limit.
    #[serde(default)]
    pub budget: Budget,
    /// A page counts as changed for the visual review only past this share of its pixels (a
    /// percent, up to 50; Chromatic's `diffThreshold`, Percy's sensitivity): for what `hide`
    /// can't name. 0: any change counts.
    #[serde(default)]
    pub visual_threshold: f64,
    /// More widths the first page is taken at (Percy's widths: a tablet's 768), each compared
    /// and reviewed like another page (kept as `@768`). Up to 3, 320 to 2560 pixels; they share
    /// a run's five other pages with `pages`.
    #[serde(default)]
    pub widths: Vec<u32>,
    /// A path of the first service's serving its OpenAPI document as JSON (`/openapi.json`,
    /// `/v3/api-docs`): read with the screenshot, its operations are compared with main's (Optic's
    /// and Bump's API diff), an operation main has and the change doesn't named as breaking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openapi: Option<String>,
    /// Up to [`MAX_ENDPOINTS`] GET paths of the first service's (`/api/users`): timed with the
    /// screenshot (the median of 10 after one to warm up) on the preview's data, which is the
    /// parent's, and compared with main's, so an endpoint that got slower shows before it lands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    /// Page states reached by a few steps before their screenshot (Chromatic's interaction
    /// tests): each taken, compared with main's and reviewed like a page (`state:<name>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<StateRule>,
    /// More browsers the first page is taken in besides Chromium (Percy's and Chromatic's
    /// browsers): `firefox`, `webkit`, each a page of its own (`browser:<name>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browsers: Vec<String>,
    /// More engines the project's flows replay in besides Chromium (`firefox`, `webkit`): each a
    /// flows' run of its own on fresh copies of the data, each checkpoint a page of its own there
    /// (`flow:<name>.<n>@<engine>`), compared only with main's in the same engine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flow_browsers: Vec<String>,
    /// The preview's Storybook (Chromatic's stories): `web`, or `web:/storybook/` when that
    /// service serves it under a path (a static build or `storybook dev`). Each story, up to
    /// [`MAX_STORIES`] (docs left out), is taken alone, clipped to what it renders, compared with
    /// main's and reviewed like a page (`story:<id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storybook: Option<String>,
    /// How many screenshot containers take the stories side by side (1 to [`MAX_STORY_RUNS`]),
    /// each up to [`MAX_STORIES`] of them: every k-th of the change's touched-first order, so
    /// each takes its share of the ones that matter first (Chromatic's parallel snapshots).
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub story_runs: u8,
    /// The first page in more modes (Chromatic's Modes): a dark color scheme, another language,
    /// another time zone, each a page of its own (`mode:<name>`), compared with main's and reviewed
    /// like a page. Up to 3.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<ModeRule>,
    /// The app's own sign-in, taken before a trusted preview's screenshot run (Percy's and
    /// Chromatic's saved logins): a page of the first service's and its steps, as a state's,
    /// where a `type` step's text may be `$NAME`, a variable of the preview's own environment (its
    /// secrets, the project's and its own variables), resolved by roll at the run and never kept.
    /// Any other typed text may be a password someone pasted: see [`LoginSteps`].
    /// The run's pages, states, crops and timings are then the signed-in ones. A fork's preview
    /// signs in with nothing: its code would get what's typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<LoginRule>,
    /// A sign-in for each service's flows, by the service's name (Meticulous's and Cypress's
    /// per-app sessions): a page of that service's and its steps, as `login`'s, taken first by
    /// every flows' run on that service (`<service>@flows`), sealed and masked as `login`'s are,
    /// never on a fork's preview. The first service's flows sign in with `login` where it has
    /// none here. Up to [`MAX_LOGINS`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub logins: BTreeMap<String, LoginRule>,
    /// The repo's paths only each service's browser runs, by the service's name (gitignore-style,
    /// as `paths`): what a change's push may leave its flows' runs alone for when their coverage on
    /// main didn't reach them (docs/previews.md, "Flows picked by what a change's code reaches").
    /// Code its server runs too (rendered there, an API route) is never in it: coverage is the
    /// browser's. None: every push replays the service's flows, as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub browser_paths: BTreeMap<String, Vec<String>>,
}

/// The most services `checks.logins` signs in on.
pub const MAX_LOGINS: usize = 10;

/// What `checks.logins.<service>`'s sealed steps are bound to: the name they were sealed under
/// when they were `checks.logins`, kept so they open without a reseal.
pub fn logins_scope(service: &str) -> String {
    format!("github.logins.{service}")
}

/// A service's name as `checks.logins` takes it: 1 to 63 of a-z, 0-9, `-` and `_`.
fn service_name_ok(s: &str) -> bool {
    (1..=63).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// `checks.login`: the page the app signs in on, and the steps that do it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRule {
    pub page: String,
    pub steps: LoginSteps,
}

impl LoginRule {
    /// The variables its `type` steps take from the preview's environment (`$NAME`).
    pub fn names(&self) -> Vec<&str> {
        self.steps.typed().filter_map(var_ref).collect()
    }
}

/// `checks.login.steps`. A `type` step's text that isn't a `$NAME` may be a password someone
/// pasted, so the steps never leave roll as written: they serialize with each such text as
/// [`MASKED`] (what `GET …/settings` answers) and print the same way, and the store keeps steps
/// that hold one sealed whole (`v1:…`, a string where the list was), opened only for a run's
/// sign-in. Steps are one list, replaced whole, so a write that sends [`MASKED`] back keeps what
/// was typed on that selector ([`LoginSteps::keep`]): changing a wait doesn't ask for the
/// password again. Read what's in them through [`LoginSteps::steps`].
#[derive(Clone, PartialEq)]
pub struct LoginSteps(KeptSteps);

#[derive(Clone, PartialEq)]
enum KeptSteps {
    Open(Vec<Step>),
    /// As the store keeps steps that type a value of their own: the sealer's `v1:…`.
    Sealed(String),
}

/// Whether a `type` step's text is a value of its own: not a `$NAME`, and something.
fn typed_literal(t: &str) -> bool {
    !t.is_empty() && var_ref(t).is_none()
}

impl LoginSteps {
    /// As the store keeps them: `sealed` is the sealer's `v1:…` of [`LoginSteps::json`].
    pub fn at_rest(sealed: String) -> LoginSteps {
        LoginSteps(KeptSteps::Sealed(sealed))
    }

    /// The sealed text, where these are steps as the store keeps them.
    pub fn sealed(&self) -> Option<&str> {
        match &self.0 {
            KeptSteps::Sealed(s) => Some(s),
            KeptSteps::Open(_) => None,
        }
    }

    /// The steps as written (none while sealed), for a run's sign-in: never for an answer, a log
    /// or an error.
    pub fn steps(&self) -> &[Step] {
        match &self.0 {
            KeptSteps::Open(steps) => steps,
            KeptSteps::Sealed(_) => &[],
        }
    }

    /// The steps as written, for the sealer: never for an answer, a log or an error.
    pub fn json(&self) -> String {
        serde_json::to_string(self.steps()).expect("steps serialize")
    }

    /// What [`LoginSteps::json`] made, read back.
    pub fn from_json(json: &str) -> Option<LoginSteps> {
        serde_json::from_str::<Vec<Step>>(json).ok().map(LoginSteps::from)
    }

    /// What its `type` steps type, as written.
    fn typed(&self) -> impl Iterator<Item = &str> {
        self.steps().iter().filter_map(|s| match s {
            Step::Type(_, t) => Some(t.as_str()),
            _ => None,
        })
    }

    /// The values of their own its `type` steps type (not a `$NAME`): what's sealed, answered as
    /// [`MASKED`] and masked wherever the preview's words are kept.
    pub fn literals(&self) -> Vec<String> {
        self.typed().filter(|t| typed_literal(t)).map(str::to_string).collect()
    }

    /// With each typed value of its own as [`MASKED`]; a `$NAME` says nothing by itself and stays.
    fn masked(&self) -> Vec<Step> {
        let shown = |s: &Step| match s {
            Step::Type(sel, t) if typed_literal(t) => Step::Type(sel.clone(), MASKED.into()),
            s => s.clone(),
        };
        self.steps().iter().map(shown).collect()
    }

    /// Each `type` step sent back as [`MASKED`] types what `old` typed on that selector (the nth
    /// such step, the nth such value), so steps read from `GET …/settings` and written back keep
    /// their values. One with nothing to keep stays [`MASKED`], which [`Settings::check`] refuses.
    fn keep(&mut self, old: &LoginSteps) {
        let KeptSteps::Open(steps) = &mut self.0 else { return };
        let mut was: Vec<(&str, &str)> = old
            .steps()
            .iter()
            .filter_map(|s| match s {
                Step::Type(sel, t) if typed_literal(t) => Some((sel.as_str(), t.as_str())),
                _ => None,
            })
            .collect();
        for s in steps {
            if let Step::Type(sel, t) = s
                && t == MASKED
                && let Some(i) = was.iter().position(|(o, _)| o == sel)
            {
                *t = was.remove(i).1.to_string();
            }
        }
    }
}

impl From<Vec<Step>> for LoginSteps {
    fn from(steps: Vec<Step>) -> LoginSteps {
        LoginSteps(KeptSteps::Open(steps))
    }
}

impl Serialize for LoginSteps {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match &self.0 {
            KeptSteps::Sealed(sealed) => sealed.serialize(s),
            KeptSteps::Open(_) => self.masked().serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for LoginSteps {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Read;
        impl<'de> serde::de::Visitor<'de> for Read {
            type Value = LoginSteps;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list of steps")
            }
            // Only what the store wrote: [`Settings::check`] refuses it from anyone else.
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<LoginSteps, E> {
                Ok(LoginSteps::at_rest(v.to_string()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, seq: A) -> std::result::Result<LoginSteps, A::Error> {
                Vec::<Step>::deserialize(serde::de::value::SeqAccessDeserializer::new(seq)).map(LoginSteps::from)
            }
        }
        d.deserialize_any(Read)
    }
}

impl std::fmt::Debug for LoginSteps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            KeptSteps::Sealed(_) => f.write_str("sealed"),
            KeptSteps::Open(_) => write!(f, "{:?}", self.masked()),
        }
    }
}

/// `replay_login`: the request that signs a replay in, and where its answer holds the session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayLogin {
    /// The service signed in to (unset: the first, as `checks.login`'s page is). Only its
    /// replayed requests carry the session: a cookie is its host's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// `POST` (unset), `PUT` or `PATCH`.
    #[serde(default = "post", skip_serializing_if = "is_post")]
    pub method: String,
    pub path: String,
    /// A JSON object, sent as `application/json`. A string in it may be `$NAME`, a variable of the
    /// preview's own environment, or a `roll://ENV[/folder]/KEY` reference into roll secrets, put
    /// in by roll at the replay and never kept. Anything else in it may be a password someone
    /// pasted: see [`LoginBody`].
    pub body: LoginBody,
    /// The top-level field of a JSON answer that holds a token, sent as `Authorization: Bearer`
    /// (unset: the answer's cookies, and its `Authorization` header when it has one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer: Option<String>,
}

fn post() -> String {
    "POST".into()
}

fn is_post(m: &str) -> bool {
    m == "POST"
}

/// The longest `replay_login.body`, as JSON.
pub const MAX_REPLAY_LOGIN_BODY: usize = 4 << 10;

/// How a value of `replay_login.body` that isn't a `$NAME` or a reference, and a value
/// `checks.login`'s steps type that isn't a `$NAME`, is answered.
pub const MASKED: &str = "***";

/// `replay_login.body`. A value in it that isn't a `$NAME` or a `roll://` reference may be a
/// password someone pasted, so the body never leaves roll as written: it serializes with each
/// such value as [`MASKED`] (what `GET …/settings` answers) and prints the same way, and the
/// store keeps it sealed whole (`v1:…`, a string where the object was), opened only for a replay's
/// sign-in. Read what's in it through [`ReplayLogin::body_with`].
#[derive(Clone, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct LoginBody(serde_json::Value);

/// What a value in a sign-in's body is.
enum Leaf<'a> {
    /// `$NAME`: a variable of the preview's own environment.
    Var(&'a str),
    /// `roll://ENV[/folder]/KEY`: a key in roll secrets.
    Reference(&'a str),
    /// Anything else: sent as it is, and never said again.
    Literal,
}

impl LoginBody {
    /// As the store keeps it: `sealed` is the sealer's `v1:…` of [`LoginBody::json`].
    pub fn at_rest(sealed: String) -> LoginBody {
        LoginBody(serde_json::Value::String(sealed))
    }

    /// The sealed text, where this is a body as the store keeps it.
    pub fn sealed(&self) -> Option<&str> {
        self.0.as_str().filter(|s| s.starts_with("v1:"))
    }

    /// The body as written, for the sealer: never for an answer, a log or an error.
    pub fn json(&self) -> String {
        self.0.to_string()
    }

    /// What [`LoginBody::json`] made, read back.
    pub fn from_json(json: &str) -> Option<LoginBody> {
        serde_json::from_str(json).ok().map(LoginBody)
    }

    /// Each value in it (not an object or an array) with its JSON pointer (`/user/password`),
    /// without recursion: a body is at most [`MAX_REPLAY_LOGIN_BODY`] of them.
    fn leaves(&self) -> Vec<(String, &serde_json::Value)> {
        let escaped = |k: &str| k.replace('~', "~0").replace('/', "~1");
        let (mut out, mut todo) = (Vec::new(), vec![(String::new(), &self.0)]);
        while let Some((at, v)) = todo.pop() {
            match v {
                serde_json::Value::Array(a) => todo.extend(a.iter().enumerate().map(|(i, x)| (format!("{at}/{i}"), x))),
                serde_json::Value::Object(o) => todo.extend(o.iter().map(|(k, x)| (format!("{at}/{}", escaped(k)), x))),
                leaf => out.push((at, leaf)),
            }
        }
        out
    }

    fn leaf(v: &serde_json::Value) -> Leaf<'_> {
        match v.as_str() {
            Some(t) if is_reference(t) => Leaf::Reference(t),
            Some(t) => var_ref(t).map_or(Leaf::Literal, Leaf::Var),
            None => Leaf::Literal,
        }
    }

    /// Whether it holds a value of its own (not a `$NAME`, not a reference): what's sealed.
    pub fn has_literal(&self) -> bool {
        self.leaves().iter().any(|(_, v)| matches!(Self::leaf(v), Leaf::Literal))
    }

    /// Its references into roll secrets: `(JSON pointer, reference)`.
    pub fn references(&self) -> Vec<(String, String)> {
        let reference = |(at, v)| match Self::leaf(v) {
            Leaf::Reference(r) => Some((at, r.to_string())),
            _ => None,
        };
        self.leaves().into_iter().filter_map(reference).collect()
    }

    /// With each value of its own as [`MASKED`]; a `$NAME` and a reference say nothing by
    /// themselves and stay. A sealed body is the sealed text.
    fn masked(&self) -> serde_json::Value {
        let mut shown = self.0.clone();
        if self.sealed().is_none() {
            for (at, v) in self.leaves() {
                if let (Leaf::Literal, Some(slot)) = (Self::leaf(v), shown.pointer_mut(&at)) {
                    *slot = serde_json::Value::String(MASKED.into());
                }
            }
        }
        shown
    }

    /// Why it isn't a body to keep: not a JSON object, too long, a look-alike of a reference
    /// (` roll://…`, `ROLL://…`), or a masked value sent back as if it were one.
    fn check(&self) -> std::result::Result<(), String> {
        if !self.0.is_object() || self.json().len() > MAX_REPLAY_LOGIN_BODY {
            return Err(format!("a JSON object up to {MAX_REPLAY_LOGIN_BODY} bytes"));
        }
        for (at, v) in self.leaves() {
            let Some(t) = v.as_str() else { continue };
            check_reference(t).map_err(|m| format!("{at}: {m}"))?;
            if t == MASKED {
                return Err(format!("{at}: {MASKED} is how a value is answered, never the value: send the body's values again, or leave replay_login out of the patch to keep it"));
            }
        }
        Ok(())
    }
}

impl Serialize for LoginBody {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.masked().serialize(s)
    }
}

impl std::fmt::Debug for LoginBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.masked())
    }
}

impl ReplayLogin {
    /// Why it isn't a sign-in to keep.
    pub fn check(&self) -> std::result::Result<(), String> {
        let name = |n: &str, max: usize| (1..=max).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        let shape = ["POST", "PUT", "PATCH"].contains(&self.method.as_str()) && page_path_ok(&self.path) && self.service.as_deref().is_none_or(|s| name(s, 63)) && self.bearer.as_deref().is_none_or(|b| name(b, 64));
        if !shape {
            return Err("a path, a method of POST, PUT or PATCH, a service's name and a bearer field's name".into());
        }
        self.body.check().map_err(|m| format!("body: {m} (a string in it may be $NAME, a variable of the preview's, or roll://ENV/KEY)"))
    }

    /// The body with each `$NAME` string replaced by what `var` gives for it and each reference
    /// by what `read` gives for it at its JSON pointer (`Err`: what one of them has nothing
    /// for), and the values put in.
    pub fn body_with(&self, var: impl Fn(&str) -> Option<String>, read: impl Fn(&str) -> Option<String>) -> std::result::Result<(Vec<u8>, Vec<String>), String> {
        let (mut body, mut used) = (self.body.0.clone(), Vec::new());
        for (at, v) in self.body.leaves() {
            let value = match LoginBody::leaf(v) {
                Leaf::Var(name) => var(name).ok_or_else(|| format!("${name} isn't a variable of the preview's"))?,
                Leaf::Reference(_) => read(&at).ok_or_else(|| format!("the reference at {at} wasn't read"))?,
                Leaf::Literal => continue,
            };
            used.push(value.clone());
            if let Some(slot) = body.pointer_mut(&at) {
                *slot = serde_json::Value::String(value);
            }
        }
        Ok((serde_json::to_vec(&body).map_err(|e| e.to_string())?, used))
    }
}

/// `$NAME` in a login's typed text: a variable's name (A-Z, 0-9 and `_`, not starting with a
/// digit, up to 64), which roll types in its place.
pub fn var_ref(t: &str) -> Option<&str> {
    let n = t.strip_prefix('$')?;
    let ok = (1..=64).contains(&n.len()) && !n.as_bytes()[0].is_ascii_digit() && n.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(n)
}

/// A mode the first page is taken in (`checks.modes`): at least one of a color scheme (`dark`,
/// `light`), a language (`de-DE`) and a time zone (`Europe/Berlin`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeRule {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

impl ModeRule {
    fn ok(&self) -> bool {
        let name = (1..=20).contains(&self.name.len()) && self.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let scheme = self.color_scheme.as_deref().is_none_or(|c| c == "dark" || c == "light");
        let locale = self.locale.as_deref().is_none_or(|l| (2..=35).contains(&l.len()) && l.split('-').all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric())));
        let tz = self.timezone.as_deref().is_none_or(|t| (1..=40).contains(&t.len()) && t.split('/').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))));
        name && scheme && locale && tz && (self.color_scheme.is_some() || self.locale.is_some() || self.timezone.is_some())
    }
}

/// A mode's page entry (`mode:dark`).
pub fn mode_entry(e: &str) -> Option<&str> {
    e.strip_prefix("mode:").filter(|n| (1..=20).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

/// A key a screenshot run's page is kept under: a path (or `svc:/path`), `@<width>`,
/// `state:<name>`, `flow:<name>.<n>`, `browser:<name>`, `mode:<name>`, `story:<id>` or `story:<id>@<browser>`.
pub fn page_key_ok(p: &str) -> bool {
    page_entry(p).is_some()
        || width_entry(p).is_some()
        || state_entry(p).is_some()
        || crate::flows::flow_entry(p).is_some()
        || mode_entry(p).is_some()
        || p.strip_prefix("browser:").is_some_and(|b| BROWSERS.contains(&b))
        || p.strip_prefix("story:").is_some_and(|s| match s.split_once('@') {
            Some((id, b)) => story_id_ok(id) && BROWSERS.contains(&b),
            None => story_id_ok(s),
        })
        || p.strip_prefix("snap:").is_some_and(snapshot_name_ok)
}

/// A snapshot's name from the team's tests (`snap:<name>`): 1 to 80 of `a-z A-Z 0-9 - _ . /`,
/// not starting with `/` or `.`.
pub fn snapshot_name_ok(n: &str) -> bool {
    (1..=80).contains(&n.len()) && !n.starts_with(['/', '.']) && !n.contains("..") && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// The most screenshot containers that take a Storybook's stories side by side (`checks.story_runs`).
pub const MAX_STORY_RUNS: usize = 4;

fn one() -> u8 {
    1
}

fn is_one(n: &u8) -> bool {
    *n == 1
}

/// The most stories one of a Storybook's runs takes (`checks.storybook`).
pub const MAX_STORIES: usize = 40;

/// `checks.storybook`'s service and where it serves Storybook (a path ending in `/`).
pub fn storybook_entry(e: &str) -> Option<(&str, &str)> {
    let label = |s: &str| !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    match page_entry(e) {
        Some((Some(svc), path)) => path.ends_with('/').then_some((svc, path)),
        _ => label(e).then_some((e, "/")),
    }
}

/// A Storybook story's id as Storybook makes them (`components-button--primary`).
pub fn story_id_ok(id: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.len() <= 100 && !p.starts_with('-') && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    id.split_once("--").is_some_and(|(a, b)| part(a) && part(b))
}

/// The browsers `checks.browsers` may name (Chromium always takes the screenshot):
/// `webkit-phone` is WebKit at a phone's size and density, as a touch device (mobile Safari's
/// engine).
pub const BROWSERS: [&str; 3] = ["firefox", "webkit", "webkit-phone"];

pub use code_preview::config::{MAX_OPTION, MAX_STATES, MAX_STEPS, STEP_KEYS, StateRule, Step, state_entry, state_name_ok, step_ok};

/// A feature flag a reviewer may set for their own view (`flags`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlagRule {
    pub name: String,
    pub options: Vec<String>,
}

/// An issuer whose tokens open the project's private previews (`bypass_issuers`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BypassIssuer {
    /// The token's `iss`, an `https://` URL (GitHub Actions': `https://token.actions.githubusercontent.com`).
    pub issuer: String,
    /// The token's `aud` (`roll-previews` when left out).
    #[serde(default = "bypass_audience")]
    pub audience: String,
    /// The token's `sub`, or a pattern of it with `*`. A shared issuer's names one tenant
    /// (roll-oidc's rule: `repo:acme/web:*` for GitHub's). Left out, only for GitHub's issuer: the
    /// preview's own repo on GitHub (`repo:<its mirror>:*`, and GitHub's ids for it and its owner),
    /// so a preview opens only to its own repo's jobs, and a repo with no connected GitHub mirror
    /// to none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Other claims the token must match (roll-oidc's claim rules: a name or a JSON pointer → a
    /// pattern), at most 10.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claims: BTreeMap<String, String>,
}

/// The issuer whose tokens' subject defaults to the preview's own repo.
pub const GITHUB_ACTIONS: &str = "https://token.actions.githubusercontent.com";
/// The most issuers a project trusts (`bypass_issuers`).
pub const MAX_BYPASS_ISSUERS: usize = 5;

fn bypass_audience() -> String {
    "roll-previews".into()
}

/// What a token must say to open a preview by a `bypass_issuers` rule ([`BypassIssuer::identity`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// Its `sub`, or a pattern of it.
    pub subject: String,
    /// What its `repository_id` and `repository_owner_id` must be: GitHub's ids for the
    /// preview's repo's mirror and its owner, under the default subject.
    pub github_ids: Option<(u64, u64)>,
}

impl BypassIssuer {
    /// What a token must say on a preview of a repo whose connected GitHub mirror is `github`:
    /// the rule's own subject, or for GitHub's issuer by default that repo's (`repo:<owner/name>:*`)
    /// pinned to GitHub's ids for it and its owner, which a rename never hands to whoever takes
    /// the old name. `Err`: nothing opens it, with why when a person can do something about it.
    pub fn identity(&self, github: Option<&crate::ports::GithubRepo>) -> Result<Identity, Option<&'static str>> {
        match (&self.subject, github) {
            (Some(s), _) => Ok(Identity { subject: s.clone(), github_ids: None }),
            (None, _) if self.issuer != GITHUB_ACTIONS => Err(None),
            (None, None) => Err(Some(OIDC_NO_MIRROR)),
            (None, Some(g)) => match g.ids {
                Some(ids) => Ok(Identity { subject: format!("repo:{}:*", g.full_name), github_ids: Some(ids) }),
                None => Err(Some(OIDC_NO_IDS)),
            },
        }
    }
}

impl BypassIssuer {
    /// The rule as it stands on a preview of a repo whose connected GitHub mirror is `github`,
    /// for a gate that checks it as written (roll apps'): [`BypassIssuer::identity`]'s subject,
    /// and under GitHub's default the repo's and owner's ids as exact claims (`/repository_id`,
    /// `/repository_owner_id`). `None`: it opens nothing there.
    pub fn resolved(&self, github: Option<&crate::ports::GithubRepo>) -> Option<BypassIssuer> {
        let id = self.identity(github).ok()?;
        let mut claims = self.claims.clone();
        if let Some((repo, owner)) = id.github_ids {
            claims.insert("/repository_id".into(), repo.to_string());
            claims.insert("/repository_owner_id".into(), owner.to_string());
        }
        Some(BypassIssuer { subject: Some(id.subject), claims, ..self.clone() })
    }
}

/// Why a token GitHub signed didn't open a preview by a rule with no subject: no mirror.
pub const OIDC_NO_MIRROR: &str = "CI's OIDC token wasn't let in: a bypass_issuers rule with no subject takes only the GitHub repository this preview's repo mirrors, and it has no connected GitHub mirror (connect it to GitHub again, or give the rule a subject)";
/// ... a mirror connected before roll kept GitHub's ids for it.
pub const OIDC_NO_IDS: &str = "CI's OIDC token wasn't let in: a bypass_issuers rule with no subject takes only the GitHub repository this preview's repo mirrors, by GitHub's ids for it, and roll doesn't know them yet (they're kept from GitHub's next delivery about it, such as a push)";

/// The most flags a project names (`flags`).
pub const MAX_FLAGS: usize = 20;

/// A reviewer's choice (the toolbar's cookie: `name:value|name:value`) as the services get it
/// (`name=value`, comma-joined): only flags the rule names, each with one of its options, once.
pub fn flags_header(rule: &[FlagRule], cookie: &str) -> Option<String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in cookie.split('|').take(MAX_FLAGS) {
        let Some((name, value)) = pair.split_once(':') else { continue };
        if rule.iter().any(|f| f.name == name && f.options.iter().any(|o| o == value)) && !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), value.to_string()));
        }
    }
    (!out.is_empty()).then(|| out.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join(","))
}

/// The most endpoints timed (`checks.endpoints`).
pub const MAX_ENDPOINTS: usize = 5;

/// The unix second `data_at` means at `now` (unix seconds): `-24h`/`-30m`/`-7d` back from now, or
/// an RFC 3339 time; `None` for anything else or more than 30 days back.
pub fn data_at_secs(rule: &str, now: i64) -> Option<i64> {
    const MAX: i64 = 30 * 86_400;
    let rule = rule.trim();
    let at = match rule.strip_prefix('-') {
        Some(rel) => {
            let (n, unit) = rel.split_at(rel.len().checked_sub(1)?);
            let n: i64 = n.parse().ok().filter(|n| *n > 0)?;
            let per = match unit {
                "m" => 60,
                "h" => 3_600,
                "d" => 86_400,
                _ => return None,
            };
            now - n.checked_mul(per)?
        }
        None => humantime::parse_rfc3339_weak(rule).ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64,
    };
    (at <= now && now - at <= MAX).then_some(at)
}

/// A width's page entry (`@768`): the first page at that width.
pub fn width_entry(e: &str) -> Option<u32> {
    e.strip_prefix('@').filter(|n| !n.starts_with('0')).and_then(|n| n.parse::<u32>().ok()).filter(|w| (320..=2560).contains(w))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Budget {
    pub load_ms: u32,
    pub bytes: u64,
    /// Largest contentful paint (Core Web Vitals' "good" is up to 2500).
    pub lcp_ms: u32,
    /// Cumulative layout shift ("good" is up to 0.1).
    pub cls: f64,
    /// Routes held to a time of their own (a trace's root span name → its p50 in ms, over the
    /// last hour's traces): over it, a route counts as a regression whatever main's does.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub routes: std::collections::BTreeMap<String, u32>,
}

/// The most routes a project budgets.
pub const MAX_ROUTE_BUDGETS: usize = 50;

pub const MAX_HIDE: usize = 20;

/// How a search branch's field is masked: `redact` (`[masked]`), `remove` (the field goes) or
/// `email` (`user-<document id>@example.invalid`, so it still looks like one and stays unique).
pub const SEARCH_MASKS: [&str; 3] = ["redact", "remove", "email"];

/// Whether `s` may go into the screenshot's stylesheet as a selector: it can't end its rule.
pub fn selector_ok(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 200 && !s.contains(['{', '}', '<', ';', '\\']) && !s.contains("/*") && s.chars().all(|c| !c.is_control())
}

pub const MAX_PAGES: usize = 10;

/// The most hosts `egress_hosts` lists.
pub const MAX_EGRESS_HOSTS: usize = 20;

/// Whether `egress_hosts` lets a preview reach `host` (a key's binding: a name, or `*.` and one),
/// as its egress proxy matches them: a name exactly, `*.example.com` any name under it.
pub fn egress_allows(egress_hosts: &[String], host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    egress_hosts.iter().any(|p| {
        let p = p.to_ascii_lowercase();
        match (p.strip_prefix('*'), host.strip_prefix('*')) {
            // A wildcard binding: only a wildcard as wide or wider reaches all it names.
            (Some(under), Some(bound)) => bound.ends_with(under),
            (Some(under), None) => host.ends_with(under) && host.len() > under.len(),
            (None, _) => p == host,
        }
    })
}

/// A host `egress_hosts` may name: lowercase DNS labels, at least two, optionally `*.` first
/// (its subdomains), never an address (a name is what the proxy checks).
pub fn egress_host_ok(h: &str) -> bool {
    let name = h.strip_prefix("*.").unwrap_or(h);
    let labels: Vec<&str> = name.split('.').collect();
    name.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        && !labels.last().is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
}

/// A `checks.pages` entry: a path of the first service's, or `<service>:<path>` of another's
/// (Percy snapshots each app). `None` when it's neither.
pub fn page_entry(e: &str) -> Option<(Option<&str>, &str)> {
    if let Some((svc, _)) = e.split_once(":/")
        && !svc.is_empty()
        && svc.len() <= 63
        && svc.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        let path = &e[svc.len() + 1..];
        return page_path_ok(path).then_some((Some(svc), path));
    }
    page_path_ok(e).then_some((None, e))
}

pub use code_preview::config::page_path_ok;

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: false,
            branches: vec!["*".into()],
            drafts: false,
            manual: false,
            paths: Vec::new(),
            ignore_paths: Vec::new(),
            skip_authors: Vec::new(),
            resources: BTreeMap::new(),
            data: Mode::Branch,
            reset_every_hours: 0,
            sleep_after_s: 600,
            ttl_hours: 168,
            max_previews: 10,
            max_bytes: 10 << 30,
            max_usd_month: 0.0,
            budget_action: BudgetAction::Notify,
            secrets: SecretsRule::default(),
            env: BTreeMap::new(),
            env_for: BTreeMap::new(),
            github: GithubRule::default(),
            checks: ChecksRule::default(),
            access: Access::Link,
            visual_review: VisualReviewRule::Off,
            regressions: RegressionsRule::Off,
            sign_off: SignOffRule::Off,
            sign_off_people: Vec::new(),
            browser_checks: BrowserChecksRule::Report,
            notes: NotesRule::Off,
            mail: MailRule::Catch,
            traces: false,
            egress: EgressRule::Open,
            egress_hosts: Vec::new(),
            egress_forks: EgressRule::Roll,
            data_forks: DataForks::Schema,
            data_at: None,
            feedback: true,
            sessions: SessionsRule::default(),
            replay_canvas: false,
            note_mail: true,
            flags: Vec::new(),
            oidc_audiences: Vec::new(),
            bypass_issuers: Vec::new(),
            oauth_callback_path: None,
            oauth_callback_paths: BTreeMap::new(),
            warm: true,
            crons: false,
            seed: None,
            release: None,
            rehearse_when_queued: false,
            replay_auto: true,
            replay_writes: false,
            replay_login: None,
            release_checks: ReleaseChecksRule::Off,
            teardown: None,
            masking: BTreeMap::new(),
            subset: BTreeMap::new(),
            relations: BTreeMap::new(),
            database: None,
        }
    }
}

impl Default for SecretsRule {
    fn default() -> Self {
        SecretsRule { base: "development".into(), allow_production: false }
    }
}

impl Default for GithubRule {
    fn default() -> Self {
        GithubRule { comment: true, status: true, deployment: true }
    }
}

impl Default for ChecksRule {
    fn default() -> Self {
        ChecksRule { screenshot: false, baseline: true, pages: Vec::new(), hide: Vec::new(), budget: Budget::default(), visual_threshold: 0.0, widths: Vec::new(), openapi: None, endpoints: Vec::new(), states: Vec::new(), browsers: Vec::new(), flow_browsers: Vec::new(), storybook: None, story_runs: 1, modes: Vec::new(), login: None, logins: BTreeMap::new(), browser_paths: BTreeMap::new() }
    }
}

/// Whether an environment name is production's.
/// Whether an environment name looks like production's. Errs on the side of yes: `prod`,
/// `production-eu`, `prd`, `live`, `main`, `master`.
/// Whether a value is a reference into roll secrets (`roll://ENV[/folder…]/KEY`), as roll
/// secrets itself reads one (`roll_secrets::Reference::parse`, the one parser). A look-alike
/// (` roll://…`, `ROLL://…`) isn't one, and isn't a value to keep either: [`check_reference`]
/// refuses it wherever a value is taken.
pub fn is_reference(v: &str) -> bool {
    matches!(roll_secrets_ref::Reference::parse(v), Ok(Some(_)))
}

/// Why a value can't be kept: a reference that's malformed, one that only looks like one
/// (` roll://…`, `ROLL://…`: never plain text), or one that names another project (a preview
/// reads its own project's environments). Plain text and a reference are both fine; roll secrets
/// checks the rest of a reference when it reads it.
pub fn check_reference(v: &str) -> std::result::Result<(), String> {
    match roll_secrets_ref::Reference::parse(v) {
        Ok(Some(r)) if r.project.is_some() => Err("a preview reads its own project's environments: roll://ENV/KEY, without PROJECT@".into()),
        Ok(_) => Ok(()),
        Err(e) => Err(e.0),
    }
}

/// The scope of a sign-in's body's references among a project's (`env_refs`); their names are
/// JSON pointers into the body.
pub const REPLAY_LOGIN_SCOPE: &str = "replay_login";

/// What `checks.login`'s sealed steps are bound to, as a rule's variable is to its scope: the name
/// they were sealed under when they were `checks.login`, kept so they open without a reseal.
pub const GITHUB_LOGIN_SCOPE: &str = "github.login";

/// The references a project's rules hold: `(scope, name, reference)`, `scope` `env`,
/// `env_for <glob>`, [`REPLAY_LOGIN_SCOPE`] or [`DATABASE_SCOPE`].
pub fn references(s: &Settings) -> Vec<(String, String, String)> {
    let login = s.replay_login.iter().flat_map(|l| l.body.references()).map(|(at, reference)| (REPLAY_LOGIN_SCOPE.to_string(), at, reference));
    std::iter::once(("env".to_string(), &s.env))
        .chain(s.env_for.iter().map(|(g, v)| (format!("env_for {g}"), v)))
        .flat_map(|(scope, vars)| vars.iter().filter(|(_, v)| is_reference(v)).map(move |(k, v)| (scope.clone(), k.clone(), v.clone())))
        .chain(login)
        .chain(s.database.iter().map(|d| (DATABASE_SCOPE.to_string(), "key".to_string(), d.key.clone())))
        .collect()
}

/// What the project's trusted previews read of roll secrets by these rules while
/// `secrets.allow_production` is on (nothing while it's off: they resolve as untrusted then): the
/// base they follow, then each reference into another environment (one into the base is the
/// base's). `place`: a reference's environment and folder as roll secrets reads it (one it can't
/// place was refused when saved, and isn't read).
pub fn trusted_reads(s: &Settings, place: impl Fn(&str) -> Option<(String, String)>) -> Vec<crate::ports::Reads> {
    if !s.secrets.allow_production {
        return Vec::new();
    }
    let base = &s.secrets.base;
    let mut out = vec![crate::ports::Reads { rule: "secrets.base".into(), env: base.clone(), folder: "/".into(), key: None }];
    for (scope, name, reference) in references(s) {
        let Some((env, folder)) = place(&reference).filter(|(env, _)| env != base) else { continue };
        let key = reference.rsplit('/').next().map(str::to_string);
        out.push(crate::ports::Reads { rule: format!("{scope}: {name}"), env, folder, key });
    }
    out
}

pub fn is_production(env: &str) -> bool {
    let e = env.to_ascii_lowercase();
    e.contains("prod") || e.split(['-', '_']).any(|w| matches!(w, "prd" | "live" | "main" | "master"))
}

/// [`ChecksRule`]'s keys, which were `github`'s until 2026-12: `github.<key>` is still read as
/// `checks.<key>` ([`upgrade`]).
pub const CHECK_KEYS: [&str; 18] = [
    "screenshot", "baseline", "pages", "hide", "budget", "visual_threshold", "widths", "openapi", "endpoints", "states", "browsers", "flow_browsers", "storybook", "story_runs", "modes", "login", "logins",
    "browser_paths",
];

/// Rules as JSON (a stored row, or a patch) in today's shape: each check key under `github` (its
/// old name, [`CHECK_KEYS`]) moved to `checks`, unless `checks` has that key too, which wins. What
/// moves is moved as it is, a sealed `login`'s `v1:…` too: its associated data never named where
/// it sits ([`GITHUB_LOGIN_SCOPE`]). Answers a line for each old key dropped for a new one.
pub fn upgrade(rules: &mut Value) -> Vec<String> {
    let Some(rules) = rules.as_object_mut() else { return Vec::new() };
    let checks_ok = rules.get("checks").is_none_or(Value::is_object);
    let Some(Value::Object(github)) = rules.get_mut("github") else { return Vec::new() };
    // A `checks` that isn't an object is refused when it's read: nothing moves into it.
    if !checks_ok {
        return Vec::new();
    }
    let moved: Vec<(&str, Value)> = CHECK_KEYS.iter().filter_map(|k| github.remove(*k).map(|v| (*k, v))).collect();
    if moved.is_empty() {
        return Vec::new();
    }
    let Value::Object(checks) = rules.entry("checks").or_insert_with(|| Value::Object(Default::default())) else { unreachable!("checked above") };
    let mut dropped = Vec::new();
    for (k, v) in moved {
        if checks.contains_key(k) {
            dropped.push(format!("github.{k} was left out: checks.{k} is set too, and it's the one kept (github.{k} is its old name)"));
        } else {
            checks.insert(k.to_string(), v);
        }
    }
    dropped
}

/// A rule a backend can't keep ([`Settings::unkept`]): its name in the settings, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unkept {
    pub rule: &'static str,
    pub why: String,
}

impl Settings {
    /// Rules as the store keeps them (JSON), read in today's shape ([`upgrade`]): `None` when they
    /// don't parse (a newer version's, say).
    pub fn parse(json: &str) -> Option<Settings> {
        let mut v: Value = serde_json::from_str(json).ok()?;
        upgrade(&mut v);
        let mut s: Settings = serde_json::from_value(v).ok()?;
        for rule in s.masking.iter_mut().filter(|(k, _)| k.starts_with("nosql:")).flat_map(|(_, cols)| cols.values_mut()) {
            if crate::mask::nosql_hash(rule) {
                *rule = "mask_default()".into();
            }
        }
        Some(s)
    }
}

impl Settings {
    /// The rules that keep a change from landing in roll (`required`), named as roll code's
    /// blockers are (`code_control::model::PREVIEW_RULES`): only those a preview can meet
    /// (a visual review needs screenshots; a release check, a `release`).
    pub fn required_rules(&self) -> Vec<String> {
        [
            ("visual", self.visual_review == VisualReviewRule::Required && self.checks.screenshot),
            ("notes", self.notes == NotesRule::Required),
            ("release", self.release_checks == ReleaseChecksRule::Required && self.release.is_some()),
            ("browser", self.browser_checks == BrowserChecksRule::Required),
            ("regressions", self.regressions == RegressionsRule::Required),
            ("sign_off", self.sign_off == SignOffRule::Required),
        ]
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(r, _)| r.to_string())
        .collect()
    }

    /// [`Self::required_rules`] where a backend that `can` do only so much runs the project's
    /// code: a visual review is never asked for where no browser runs beside a preview (no
    /// screenshot would ever be taken, and the change would wait for good). `can` comes from what
    /// runs the code ([`crate::ports::Apps::can`]), never from the project's rules or its code:
    /// nothing a change's author sets lets go of a rule where it can run.
    pub fn required_rules_here(&self, can: &crate::ports::Can) -> Vec<String> {
        self.required_rules().into_iter().filter(|rule| rule != "visual" || self.browser_for(can, true)).collect()
    }

    /// Whether roll's browser takes the pages of this project's previews (`trusted`: of the
    /// repo's own code; a fork's otherwise) on a backend that `can` so much. One that's a job of
    /// its own (a Fargate task, which has the internet) never loads the pages of code held to
    /// roll's products (docs/previews.md, "Roll-only egress on the fleet").
    pub fn browser_for(&self, can: &crate::ports::Can, trusted: bool) -> bool {
        can.browser && (can.browser_beside || self.egress_for(trusted) == EgressRule::Open)
    }

    /// The rules among these a backend that `can` do only so much couldn't keep, each with why:
    /// refused when they're saved (a 400 naming the first). `egress_forks: "roll"` isn't among
    /// them: it's the default, so every project has it, and there's no rule that lets forks in
    /// or keeps them out to refuse it with (a fork's head runs once a writer approves it). Where
    /// it can't be kept an approved fork's preview doesn't start ([`Self::unkept_at_start`]),
    /// and a save says so ([`Self::unkept_forks`]).
    pub fn unkept(&self, can: &crate::ports::Can) -> Vec<Unkept> {
        let mut out = Vec::new();
        if self.egress == EgressRule::Roll
            && let Some(why) = self.cant_close(can)
        {
            out.push(Unkept { rule: "egress", why: format!("\"roll\" can't be kept here: {why}, so the preview wouldn't start. Leave it \"open\", or run the project's previews where roll closes a network (Docker)") });
        }
        if self.visual_review == VisualReviewRule::Required && !self.browser_for(can, true) {
            let why = match can.browser {
                true => format!("this server's runtime ({}) runs its browser as a task of its own, with the internet, which never loads the pages of code held to roll's products (egress: \"roll\")", can.runtime),
                false => format!("this server's runtime ({}) runs no browser beside a preview", can.runtime),
            };
            out.push(Unkept {
                rule: "visual_review",
                why: format!("\"required\" can't be kept here: {why}, so no screenshot is taken and a change it held could never be reviewed. \"check\" and \"off\" hold nothing; or run the project's previews where roll takes screenshots (Docker)"),
            });
        }
        out
    }

    /// Why `egress_forks: "roll"` (with `egress` open) can't be kept by a backend that `can` do
    /// only so much, said when the rules are saved: an approved fork's preview won't start there.
    pub fn unkept_forks(&self, can: &crate::ports::Can) -> Option<String> {
        if self.egress != EgressRule::Open || self.egress_forks != EgressRule::Roll {
            return None;
        }
        let why = self.cant_close(can)?;
        Some(format!("egress_forks: \"roll\" can't be kept here: {why}. An approved fork's preview doesn't start (it never runs with the internet unasked); \"open\" lets it run reaching what the project's own previews do"))
    }

    /// Why a preview of a head that's `trusted` or not can't start on a backend that `can` do
    /// only so much, under these rules (ones saved before a rule was refused at save, and
    /// `egress_forks`' default): its code is held to roll's products where no network can be
    /// closed. `None`: nothing keeps it from starting.
    pub fn unkept_at_start(&self, trusted: bool, can: &crate::ports::Can) -> Option<String> {
        if self.egress_for(trusted) != EgressRule::Roll {
            return None;
        }
        let why = self.cant_close(can)?;
        let rule = if self.egress == EgressRule::Roll { "egress" } else { "egress_forks" };
        Some(format!("not started: {rule}: \"roll\" can't be kept here ({why}), and its code never runs with the internet unasked"))
    }

    /// Why a preview of a head that's `trusted` or not, with branches of `kinds`, can't start on
    /// a backend that `can` do only so much: its code is held to roll's products, and its closed
    /// network there reaches them only over HTTPS (`Can::closed_products` false: a closed task on
    /// the fleet, until internal names for the others are in: docs/previews.md, `## Next`), so a
    /// branch of a kind reached over another protocol would be out of its reach. `None`: nothing
    /// keeps it from starting.
    pub fn unkept_products(&self, trusted: bool, can: &crate::ports::Can, kinds: &[crate::Kind]) -> Option<String> {
        use crate::Kind;
        if can.closed_products || !can.closed_egress || self.egress_for(trusted) != EgressRule::Roll {
            return None;
        }
        let wire = |k: &Kind| matches!(k, Kind::Postgres | Kind::Neon | Kind::Redis | Kind::Nosql | Kind::Stream | Kind::Queue);
        let mut out: Vec<&str> = kinds.iter().filter(|k| wire(k)).map(|k| k.as_str()).collect();
        out.sort();
        out.dedup();
        if out.is_empty() {
            return None;
        }
        let rule = if self.egress == EgressRule::Roll { "egress" } else { "egress_forks" };
        Some(format!(
            "not started: {rule}: \"roll\" holds its code to roll's products, and on this server's runtime ({}) a closed preview reaches them only over HTTPS, so its {} {} would be out of its reach. Leave {rule} \"open\", or run the project's previews where roll closes a network (Docker)",
            can.runtime,
            out.join(", "),
            if out.len() == 1 { "branch" } else { "branches" }
        ))
    }

    /// Why a preview's code can't be held to roll's products where `can` says so: its services'
    /// network, or (where something else closes that) a command's of the project's that roll's
    /// own runtime runs.
    fn cant_close(&self, can: &crate::ports::Can) -> Option<String> {
        if !can.closed_egress {
            return Some(format!("this server's runtime ({}) can't close a preview's network", can.runtime));
        }
        let job = [("seed", &self.seed), ("release", &self.release), ("teardown", &self.teardown)].into_iter().find(|(_, j)| j.is_some()).map(|(name, _)| name);
        match job {
            Some(name) if !can.closed_jobs => Some(format!("this server's runtime ({}) can't close the network its {name} command runs on", can.runtime)),
            _ => None,
        }
    }

    /// What a preview's code may reach: the project's rule, and for a fork's head (`trusted`
    /// false) `egress_forks` where the project's is open.
    pub fn egress_for(&self, trusted: bool) -> EgressRule {
        if trusted { self.egress } else if self.egress == EgressRule::Roll { EgressRule::Roll } else { self.egress_forks }
    }

    /// These settings with `patch`'s fields on top (objects merge, everything else replaces),
    /// checked.
    pub fn patched(&self, patch: &Value) -> Result<Settings> {
        if !patch.is_object() {
            return Err(Error::BadRequest("settings are a JSON object".into()));
        }
        // The old names of the check rules (`checks.screenshot`) are `checks`'s.
        let mut patch = patch.clone();
        upgrade(&mut patch);
        let patch = &patch;
        let mut v = serde_json::to_value(self).expect("settings serialize");
        merge(&mut v, patch);
        let mut s: Settings = serde_json::from_value(v).map_err(|e| Error::BadRequest(format!("settings: {e}")))?;
        // A sign-in's body serializes masked: one the patch doesn't name is the one there was.
        if patch.get("replay_login").is_none() {
            s.replay_login = self.replay_login.clone();
        }
        // A sign-in's typed values serialize masked too: one that comes back that way (a patch
        // that leaves `checks.login` out, or sends what it read) is the one there was.
        if let (Some(new), Some(old)) = (&mut s.checks.login, &self.checks.login) {
            new.steps.keep(&old.steps);
        }
        // Each service's the same way, by its name.
        for (svc, new) in s.checks.logins.iter_mut() {
            if let Some(old) = self.checks.logins.get(svc) {
                new.steps.keep(&old.steps);
            }
        }
        // Sign-off people as they're kept: handles without their `@`, in lower case, once each
        // (one that isn't a handle stays as written, for `check` to refuse by name).
        let mut people: Vec<String> = Vec::new();
        for raw in std::mem::take(&mut s.sign_off_people) {
            let h = sign_off_handle(&raw).unwrap_or(raw);
            if !people.contains(&h) {
                people.push(h);
            }
        }
        s.sign_off_people = people;
        s.check()?;
        Ok(s)
    }

    pub fn check(&self) -> Result<()> {
        let bad = |m: String| Err(Error::BadRequest(m));
        if self.release_checks != ReleaseChecksRule::Off && self.release.is_none() {
            return bad("release_checks: checks a release; set `release` first".into());
        }
        if self.sign_off_people.len() > MAX_SIGN_OFF_PEOPLE {
            return bad(format!("sign_off_people: at most {MAX_SIGN_OFF_PEOPLE} people"));
        }
        if let Some(h) = self.sign_off_people.iter().find(|h| sign_off_handle(h).as_ref() != Some(*h)) {
            return bad(format!("sign_off_people: {h:?} isn't a roll handle"));
        }
        if self.sign_off != SignOffRule::Off && self.sign_off_people.is_empty() {
            return bad("sign_off: asks the people the project names; name them first (`sign_off_people`)".into());
        }
        if self.branches.is_empty() || self.branches.len() > MAX_BRANCH_GLOBS || self.branches.iter().any(|b| b.is_empty() || b.len() > 200) {
            return bad(format!("branches: 1–{MAX_BRANCH_GLOBS} globs of 1–200 characters"));
        }
        if self.skip_authors.len() > MAX_BRANCH_GLOBS || self.skip_authors.iter().any(|a| a.is_empty() || a.len() > 200) {
            return bad(format!("skip_authors: at most {MAX_BRANCH_GLOBS} globs of 1–200 characters"));
        }
        for (name, list) in [("paths", &self.paths), ("ignore_paths", &self.ignore_paths)] {
            if list.len() > MAX_BRANCH_GLOBS || list.iter().any(|p| p.len() > 200 || code_control::review::pattern::Pattern::new(p).is_none()) {
                return bad(format!("{name}: at most {MAX_BRANCH_GLOBS} patterns of 1–200 characters"));
            }
            if let Some(p) = list.iter().find(|p| p.trim_start().starts_with('!')) {
                return bad(format!("{name}: {p:?}: negation (!) isn't supported; narrow `paths` instead"));
            }
        }
        for key in self.resources.keys() {
            let Some((kind, r)) = key.split_once(':') else { return bad(format!("resources: {key:?} isn't \"<kind>:<ref>\"")) };
            let kind = Kind::parse(kind)?;
            if self.resources[key] == ResourceRule::Schema && !kind.has_schema_mode() {
                return bad(format!("resources: {key}: a {} branch can't be structure-only yet; branch it or skip it", kind.as_str()));
            }
            if self.resources[key] == ResourceRule::Subset && !kind.has_subset_mode() {
                return bad(format!("resources: {key}: only a Postgres branch can be a subset; branch it, make it structure-only or skip it"));
            }
            if r.is_empty() {
                return bad(format!("resources: {key:?} has no ref"));
            }
        }
        if !(60..=7 * 86_400).contains(&self.sleep_after_s) {
            return bad("sleep_after_s: 60 to 604800".into());
        }
        if self.egress_hosts.len() > MAX_EGRESS_HOSTS {
            return bad(format!("egress_hosts: at most {MAX_EGRESS_HOSTS}"));
        }
        if let Some(h) = self.egress_hosts.iter().find(|h| !egress_host_ok(h)) {
            return bad(format!("egress_hosts: {h:?} isn't a host name (api.stripe.com, or *.sentry.io for its subdomains)"));
        }
        if !self.egress_hosts.is_empty() && self.egress != EgressRule::Roll && self.egress_forks != EgressRule::Roll {
            return bad("egress_hosts: only with egress (or egress_forks) \"roll\" (with \"open\" everything is reachable)".into());
        }
        if !(1..=24 * 90).contains(&self.ttl_hours) {
            return bad("ttl_hours: 1 to 2160".into());
        }
        if self.reset_every_hours > 24 * 90 {
            return bad("reset_every_hours: 0 (never) to 2160".into());
        }
        if !(1..=SESSION_DAYS_MAX).contains(&self.sessions.days) {
            return bad(format!("sessions.days: 1 to {SESSION_DAYS_MAX}"));
        }
        if !(1..=500).contains(&self.max_previews) {
            return bad("max_previews: 1 to 500".into());
        }
        if !self.max_usd_month.is_finite() || self.max_usd_month < 0.0 {
            return bad("max_usd_month: 0 (no cap) or more".into());
        }
        if self.max_bytes < (1 << 20) {
            return bad("max_bytes: at least 1 MiB".into());
        }
        let base = &self.secrets.base;
        if base.is_empty() || base.len() > 64 || !base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return bad("secrets.base: an environment name (1–64 of a-z, 0-9, - and _)".into());
        }
        // A `roll://ENV[/folder]/KEY` value is a reference into roll secrets, read there with the
        // preview's environment (untrusted: never a protected environment or a sensitive key).
        for (glob, vars) in std::iter::once(("env", &self.env)).chain(self.env_for.iter().map(|(g, v)| (g.as_str(), v))) {
            for (k, v) in vars {
                // One that reads as a reference only once trimmed or lowercased is refused, not
                // kept as text.
                if let Err(m) = check_reference(v) {
                    return bad(format!("{glob}: {k}: {m}"));
                }
            }
        }
        if is_production(base) && !self.secrets.allow_production {
            return bad(format!("secrets.base {base:?} is production's: set secrets.allow_production to inherit it"));
        }
        for (name, job) in [("seed", &self.seed), ("release", &self.release), ("teardown", &self.teardown)] {
            let Some(job) = job else { continue };
            if job.image.trim().is_empty() || job.image.len() > 255 || job.image.contains(char::is_whitespace) {
                return bad(format!("{name}.image: an image reference"));
            }
            if job.run.trim().is_empty() || job.run.len() > 8192 {
                return bad(format!("{name}.run: a command, at most 8 KiB"));
            }
            if !(10..=3600).contains(&job.timeout_s) {
                return bad(format!("{name}.timeout_s: 10 to 3600"));
            }
            if !(64..=16384).contains(&job.memory_mb) {
                return bad(format!("{name}.memory_mb: 64 to 16384"));
            }
            if name != "seed" && (job.base || !job.inputs.is_empty()) {
                return bad(format!("{name}: base and inputs are the seed's only"));
            }
            if job.inputs.len() > MAX_SEED_INPUTS {
                return bad(format!("{name}.inputs: at most {MAX_SEED_INPUTS} files"));
            }
            for path in &job.inputs {
                let parts_ok = path.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
                if path.len() > 512 || !parts_ok || path.contains(['\\', '\0']) {
                    return bad(format!("{name}.inputs: {path:?} isn't a file's path in the repo (a/b.sql, no leading /, . or ..)"));
                }
            }
        }
        if self.data == Mode::Subset {
            return bad("data: branch or schema (a subset is a Postgres resource's: resources {\"postgres:<ref>\": \"subset\"})".into());
        }
        for (key, rule) in &self.subset {
            if key.strip_prefix("postgres:").is_none_or(str::is_empty) {
                return bad(format!("subset: {key:?} isn't \"postgres:<ref>\" (only Postgres branches can be a subset)"));
            }
            if let Err(e) = rule.check() {
                return bad(format!("subset: {key}: {e}"));
            }
        }
        for (key, relations) in &self.relations {
            if key.strip_prefix("postgres:").is_none_or(str::is_empty) {
                return bad(format!("relations: {key:?} isn't \"postgres:<ref>\" (only Postgres branches follow relations)"));
            }
            if relations.len() > MAX_RELATIONS {
                return bad(format!("relations: {key}: at most {MAX_RELATIONS}"));
            }
            let mut seen = std::collections::BTreeSet::new();
            for r in relations {
                let sides = r.sides().map_err(|e| Error::BadRequest(format!("relations: {key}: {e}")))?;
                if !seen.insert(sides) {
                    return bad(format!("relations: {key}: {r} is there twice"));
                }
            }
        }
        if let Some(d) = &self.database {
            d.check().map_err(Error::BadRequest)?;
            // A Neon branch carries the parent's rows as they are (roll masks only its own), so a
            // fork's preview would get production's rows unmasked: forks stay on structure only.
            if self.data_forks == DataForks::Same {
                return bad("data_forks: \"same\" can't be kept with `database` on Neon: a Neon branch carries its parent's rows unmasked, so a fork's preview would get them. Forks get structure only on roll's Postgres; leave data_forks \"schema\"".into());
            }
            // A closed network's only way out is the egress proxy, which passes HTTPS and HTTP
            // only (`egress.js`): a Postgres connection to the branch's endpoint can't go
            // through it, so the preview would start without its database.
            if self.egress == EgressRule::Roll {
                return bad("egress: \"roll\" can't be kept with `database` on Neon: a closed network reaches nothing outside roll but HTTPS through its proxy, and the Neon branch is a Postgres connection. Leave egress \"open\", or keep the database on roll's Postgres".into());
            }
        }
        for (key, cols) in &self.masking {
            // roll masks only its own branches: an outside provider's is its data as it is, and a
            // Postgres rule beside one would read as if the preview's database were masked.
            if key.starts_with("neon:") || (self.database.is_some() && key.starts_with("postgres:") && !cols.is_empty()) {
                return bad(format!(
                    "masking: {key}: masks can't run on a Neon branch, and with `database` on Neon a preview's database is one: remove the masks, or keep the database on roll's Postgres"
                ));
            }
            let of = |k: &str| key.strip_prefix(k).is_some_and(|r| !r.is_empty());
            let (postgres, search) = (of("postgres:"), of("search:"));
            if !postgres && !search && !of("nosql:") {
                return bad(format!("masking: {key:?} isn't \"postgres:<ref>\", \"nosql:<ref>\" or \"search:<ref>\" (only those branches can mask)"));
            }
            if cols.len() > 200 {
                return bad(format!("masking: {key}: at most 200 columns"));
            }
            if search {
                // `index.field` (a nested field's path: `users.address.city`; a data stream's
                // backing index starts with a dot: `.ds-logs-….user.email`) → a search rule, or
                // `keep` (one that looks like people's data, masked by default, left as it is).
                for (field, rule) in cols {
                    let named = if field.starts_with(".ds-") { &field[1..] } else { field.as_str() };
                    let ok = field.len() <= 200 && named.split('.').count() >= 2 && !named.split('.').any(str::is_empty) && !field.contains(['*', ',', '/', ' ', '\\']);
                    if !ok || !(SEARCH_MASKS.contains(&rule.as_str()) || rule == crate::mask::KEEP) {
                        return bad(format!("masking: {key}: {field:?} → {rule:?} isn't \"index.field\" → one of {}, or keep", SEARCH_MASKS.join(", ")));
                    }
                }
                continue;
            }
            for (col, f) in cols {
                // A Postgres mask may go on into the column's JSON (`schema.table.column.profile.email`,
                // as a search mask names a nested field); arrays on the way are walked, so no `[]`.
                let parts = col.split('.').count();
                let inside = postgres && (4..=3 + crate::mask::MAX_JSON_PATH).contains(&parts);
                if !(parts == 3 || inside) || col.split('.').any(str::is_empty) || col.len() > 200 || f.trim().is_empty() || f.len() > 200 {
                    return bad(format!("masking: {key}: {col:?} → {f:?} isn't \"schema.table.column\" → a rule{}", if postgres { " (or \"schema.table.column.path.in.its.json\", 8 keys deep at most)" } else { "" }));
                }
                if !postgres && crate::mask::nosql_hash(f) {
                    return bad(format!("masking: {key}: {col}: mask_hash can't be a rule: anyone can hash a value they guess and compare. Use mask_default() or mask_null()"));
                }
                if inside && col.contains(['[', ']']) {
                    return bad(format!("masking: {key}: {col:?}: a path inside a column's JSON names keys only, and every element of an array on the way is masked: write contacts.phone, not contacts[].phone"));
                }
                if postgres && !crate::mask::is_rule(f) && (inside || f.trim() != crate::mask::KEEP) {
                    return bad(format!("masking: {key}: {col}: {f:?} isn't a rule ({}{})", crate::mask::RULES, if inside { "" } else { ", or keep" }));
                }
                // A rule for the column masks all of it: one for a path inside it would never run.
                let column = col.splitn(4, '.').take(3).collect::<Vec<_>>().join(".");
                if inside && cols.get(&column).is_some_and(|r| r.trim() != crate::mask::KEEP) {
                    return bad(format!("masking: {key}: {col}: {column} has a rule of its own, which masks all of it: keep one of the two"));
                }
            }
        }
        if self.env.len() > MAX_ENV {
            return bad(format!("env: at most {MAX_ENV} variables"));
        }
        if self.env_for.len() > MAX_BRANCH_GLOBS || self.env_for.keys().any(|g| g.is_empty() || g.len() > 200) {
            return bad(format!("env_for: at most {MAX_BRANCH_GLOBS} branch globs of 1–200 characters"));
        }
        if self.env_for.values().map(BTreeMap::len).sum::<usize>() > MAX_ENV {
            return bad(format!("env_for: at most {MAX_ENV} variables in all"));
        }
        for (k, v) in self.env.iter().chain(self.env_for.values().flatten()) {
            let name_ok = !k.is_empty()
                && k.len() <= 128
                && k.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !name_ok || k.starts_with("ROLL_") {
                return bad(format!("env: {k:?} isn't a variable name (ROLL_* is roll's)"));
            }
            if v.len() > 32 << 10 {
                return bad(format!("env: {k} is over 32 KiB"));
            }
        }
        if self.checks.hide.len() > MAX_HIDE || !self.checks.hide.iter().all(|s| selector_ok(s)) {
            return bad(format!("checks.hide: at most {MAX_HIDE} CSS selectors of up to 200 characters (no braces, semicolons or comments)"));
        }
        if let Some(at) = &self.data_at {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            if data_at_secs(at, now).is_none() {
                return bad(format!("data_at: {at:?} isn't -<n>m, -<n>h, -<n>d or an RFC 3339 time within 30 days"));
            }
        }
        let w = &self.checks.widths;
        if w.len() > 3 || w.iter().any(|x| width_entry(&format!("@{x}")).is_none()) || (1..w.len()).any(|i| w[..i].contains(&w[i])) {
            return bad("checks.widths: up to 3 different widths, 320 to 2560 pixels".into());
        }
        if !(0.0..=50.0).contains(&self.checks.visual_threshold) {
            return bad("checks.visual_threshold: a percent from 0 to 50".into());
        }
        let b = &self.checks.budget;
        if b.load_ms > 600_000 || b.bytes > 10 << 30 || b.lcp_ms > 600_000 || !(0.0..=100.0).contains(&b.cls) {
            return bad("checks.budget: load_ms and lcp_ms up to 600000, bytes up to 10 GiB, cls from 0 to 100".into());
        }
        if b.routes.len() > MAX_ROUTE_BUDGETS || b.routes.iter().any(|(name, ms)| name.trim().is_empty() || name.len() > 200 || name.chars().any(char::is_control) || *ms == 0 || *ms > 600_000) {
            return bad(format!("checks.budget.routes: up to {MAX_ROUTE_BUDGETS} routes (a trace's root span name, as GET /orders), each 1 to 600000 ms"));
        }
        let pages = &self.checks.pages;
        if pages.len() > MAX_PAGES || pages.iter().any(|p| page_entry(p).is_none() || p == "/") || pages.iter().enumerate().any(|(i, p)| pages[..i].contains(p)) {
            return bad(format!(
                "checks.pages: at most {MAX_PAGES} different paths besides /, each starting with / or naming a service (admin:/users), up to 200 characters, no #, quotes or spaces"
            ));
        }
        let states = &self.checks.states;
        let bad_state = states.iter().enumerate().any(|(i, s)| {
            !state_name_ok(&s.name) || states[..i].iter().any(|o| o.name == s.name) || !page_path_ok(&s.page) || s.steps.is_empty() || s.steps.len() > MAX_STEPS || !s.steps.iter().all(step_ok)
        });
        if states.len() > MAX_STATES || bad_state {
            return bad(format!(
                "checks.states: at most {MAX_STATES}, each a name (a-z, 0-9, -), a page of the first service's and 1 to {MAX_STEPS} steps: click or type on a selector (text up to 200 characters), press one of {}, or wait up to 5000 ms",
                STEP_KEYS.join(", ")
            ));
        }
        if let Some(l) = &self.checks.login {
            let steps = l.steps.steps();
            if !page_path_ok(&l.page) || steps.is_empty() || steps.len() > MAX_STEPS || !steps.iter().all(step_ok) {
                return bad(format!("checks.login: a page of the first service's and 1 to {MAX_STEPS} steps, as a state's; a type step's text may be $NAME, a variable of the preview's"));
            }
            if l.steps.typed().any(|t| t == MASKED) {
                return bad(format!("checks.login: {MASKED} is how a typed value is answered, never the value: type it again (or $NAME, a variable of the preview's); it's kept only for a step that still types on the selector it had"));
            }
        }
        if self.checks.logins.len() > MAX_LOGINS {
            return bad(format!("checks.logins: at most {MAX_LOGINS} services"));
        }
        if self.checks.browser_paths.len() > MAX_LOGINS {
            return bad(format!("checks.browser_paths: at most {MAX_LOGINS} services"));
        }
        for (svc, list) in &self.checks.browser_paths {
            if !service_name_ok(svc) || list.len() > MAX_BRANCH_GLOBS || list.iter().any(|p| p.len() > 200 || p.trim_start().starts_with('!') || code_control::review::pattern::Pattern::new(p).is_none()) {
                return bad(format!("checks.browser_paths.{svc}: a service's name (a-z, 0-9, - and _), and at most {MAX_BRANCH_GLOBS} patterns of 1–200 characters (gitignore-style, no negation) of what only its browser runs"));
            }
        }
        for (svc, l) in &self.checks.logins {
            let steps = l.steps.steps();
            if !service_name_ok(svc) || !page_path_ok(&l.page) || steps.is_empty() || steps.len() > MAX_STEPS || !steps.iter().all(step_ok) {
                return bad(format!("checks.logins.{svc}: a service's name (a-z, 0-9, - and _), and a page of that service's and 1 to {MAX_STEPS} steps, as checks.login's"));
            }
            if l.steps.typed().any(|t| t == MASKED) {
                return bad(format!("checks.logins.{svc}: {MASKED} is how a typed value is answered, never the value: type it again (or $NAME, a variable of the preview's); it's kept only for a step that still types on the selector it had"));
            }
        }
        if let Some(Err(m)) = self.replay_login.as_ref().map(ReplayLogin::check) {
            return bad(format!("replay_login: {m}"));
        }
        let br = &self.checks.browsers;
        if br.iter().enumerate().any(|(i, b)| !BROWSERS.contains(&b.as_str()) || br[..i].contains(b)) {
            return bad(format!("checks.browsers: some of {}, each once (Chromium always takes the screenshot)", BROWSERS.join(", ")));
        }
        let fb = &self.checks.flow_browsers;
        if fb.iter().enumerate().any(|(i, b)| !crate::flows::FLOW_BROWSERS.contains(&b.as_str()) || fb[..i].contains(b)) {
            return bad(format!("checks.flow_browsers: some of {}, each once (Chromium always replays the flows)", crate::flows::FLOW_BROWSERS.join(", ")));
        }
        let modes = &self.checks.modes;
        if modes.len() > 3 || modes.iter().enumerate().any(|(i, m)| !m.ok() || modes[..i].iter().any(|n| n.name == m.name)) {
            return bad("checks.modes: up to 3, each a name (a-z, 0-9, -) and a color_scheme (dark or light), a locale (de-DE) or a timezone (Europe/Berlin)".into());
        }
        if !(1..=MAX_STORY_RUNS as u8).contains(&self.checks.story_runs) {
            return bad(format!("checks.story_runs: 1 to {MAX_STORY_RUNS} screenshot containers taking the stories side by side"));
        }
        if self.checks.storybook.as_deref().is_some_and(|s| storybook_entry(s).is_none()) {
            return bad("checks.storybook: the name of the service that serves Storybook (web), and the path it's under when not / (web:/storybook/, ending in /)".into());
        }
        let word = |s: &str| (1..=60).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        let flags_ok = self.flags.len() <= MAX_FLAGS
            && self.flags.iter().enumerate().all(|(i, f)| {
                word(&f.name) && !self.flags[..i].iter().any(|g| g.name == f.name) && (1..=10).contains(&f.options.len()) && f.options.iter().enumerate().all(|(j, o)| word(o) && !f.options[..j].contains(o))
            });
        let auds = &self.oidc_audiences;
        if auds.len() > 5 || auds.iter().enumerate().any(|(i, a)| a.is_empty() || a.len() > 256 || a.chars().any(|c| c.is_control() || c.is_whitespace()) || auds[..i].contains(a)) {
            return bad("oidc_audiences: at most 5 different audiences, each 1-256 characters with no spaces (sts.amazonaws.com)".into());
        }
        if let Some(p) = &self.oauth_callback_path {
            crate::oauth::check_app_path(p).map_err(Error::BadRequest)?;
        }
        if self.oauth_callback_paths.len() > crate::oauth::MAX_APP_PATHS {
            return bad(format!("oauth_callback_paths: at most {} provider hosts", crate::oauth::MAX_APP_PATHS));
        }
        for (host, p) in &self.oauth_callback_paths {
            crate::oauth::check_host(host).map_err(Error::BadRequest)?;
            crate::oauth::check_app_path(p).map_err(|e| Error::BadRequest(format!("oauth_callback_paths[{host}]: {}", e.trim_start_matches("oauth_callback_path: "))))?;
        }
        for (i, b) in self.bypass_issuers.iter().enumerate() {
            let usage = || format!("bypass_issuers: at most {MAX_BYPASS_ISSUERS}, each an issuer (an https:// URL of at most 512 characters, the token's iss), an audience (1-256 characters, the token's aud; roll-previews by default) and a subject (the token's sub, or a pattern of it with *; left out only for {GITHUB_ACTIONS}, where it's the preview's own repo), each issuer and subject once");
            let url_ok = b.issuer.strip_prefix("https://").is_some_and(|h| !h.is_empty() && !h.ends_with('/')) && b.issuer.len() <= 512 && !b.issuer.chars().any(|c| c.is_control() || c.is_whitespace());
            let aud_ok = (1..=256).contains(&b.audience.len()) && !b.audience.chars().any(|c| c.is_control() || c.is_whitespace());
            let sub_ok = match &b.subject {
                Some(s) => (1..=512).contains(&s.len()) && !s.chars().all(|c| c == '*') && !s.chars().any(char::is_control),
                None => b.issuer == GITHUB_ACTIONS,
            };
            let twice = self.bypass_issuers[..i].iter().any(|o| o.issuer == b.issuer && o.subject == b.subject);
            if i >= MAX_BYPASS_ISSUERS || !url_ok || !aud_ok || !sub_ok || twice {
                return bad(usage());
            }
            // A shared issuer's subject names one tenant (roll-oidc's rule, never optional): the
            // default names the preview's own repo, checked as one, with the ids it's pinned to
            // counted among its claims, as roll apps' gate is sent it.
            let mirror = crate::ports::GithubRepo { full_name: "owner/repo".into(), ids: Some((1, 1)) };
            let r = b.resolved(Some(&mirror)).unwrap_or_else(|| b.clone());
            if let Err(why) = roll_oidc::check_identity(&r.issuer, r.subject.as_deref().unwrap_or_default(), &r.claims) {
                return bad(format!("bypass_issuers: {why}"));
            }
        }
        if !flags_ok {
            return bad(format!("flags: at most {MAX_FLAGS}, each a name and 1-10 options, every one of 1-60 letters, digits, -, _ or ., each once"));
        }
        let eps = &self.checks.endpoints;
        if eps.len() > MAX_ENDPOINTS || eps.iter().any(|p| !page_path_ok(p)) || eps.iter().enumerate().any(|(i, p)| eps[..i].contains(p)) {
            return bad(format!("checks.endpoints: at most {MAX_ENDPOINTS} different GET paths of the first service's (/api/users), up to 200 characters, no #, quotes or spaces"));
        }
        if self.checks.openapi.as_deref().is_some_and(|p| !page_path_ok(p)) {
            return bad("checks.openapi: a path of the first service's (/openapi.json), up to 200 characters, no #, quotes or spaces".into());
        }
        Ok(())
    }

    /// Whether a branch of `kind`'s `parent` made in `mode` is masked (docs/previews.md, "Safe by
    /// default"): a Postgres, NoSQL or search branch with rows (`branch`, `subset`) always is,
    /// every column that looks like people's data masked unless a rule says otherwise (`keep`),
    /// whether or not the project wrote any; a structure-only one where its rules mask something.
    pub fn masks(&self, kind: Kind, parent: &str, mode: Mode) -> bool {
        matches!(kind, Kind::Postgres | Kind::Nosql | Kind::Search) && (mode != Mode::Schema || self.masking.get(&format!("{}:{parent}", kind.as_str())).is_some_and(|c| !c.is_empty()))
    }

    /// How a project resource is branched, or `None` to leave it out. With `data: "schema"`,
    /// a kind that can't be structure-only is left out unless a rule says to branch it: a
    /// project that asked for no rows never gets a full copy by default.
    pub fn mode_of(&self, kind: Kind, r#ref: &str) -> Option<Mode> {
        match self.resources.get(&format!("{}:{}", kind.as_str(), r#ref)) {
            Some(ResourceRule::Skip) => None,
            Some(ResourceRule::Schema) => kind.has_schema_mode().then_some(Mode::Schema),
            Some(ResourceRule::Branch) => Some(Mode::Branch),
            Some(ResourceRule::Subset) => kind.has_subset_mode().then_some(Mode::Subset),
            None if self.data == Mode::Schema && !kind.has_schema_mode() => None,
            None => Some(self.data),
        }
    }

    /// [`Self::mode_of`] for a preview: a fork's (`trusted` false) is held to the structure by
    /// `data_forks`, a kind that can't be structure-only left out.
    pub fn mode_for(&self, kind: Kind, r#ref: &str, trusted: bool) -> Option<Mode> {
        let mode = self.mode_of(kind, r#ref)?;
        if trusted || self.data_forks == DataForks::Same || mode == Mode::Schema {
            return Some(mode);
        }
        kind.has_schema_mode().then_some(Mode::Schema)
    }
}

fn merge(into: &mut Value, patch: &Value) {
    match (into, patch) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    // `resources`, `env`, `env_for`, `masking`, `subset`, `relations` and `oauth_callback_paths` are maps: a patch replaces them
                    // whole, so a key can be removed. `replay_login` is one request: replaced
                    // whole too, so its body never keeps a field of the one before; so is
                    // `database` (a parent left out is the default branch, not the last one).
                    Some(slot) if v.is_object() && !matches!(k.as_str(), "resources" | "env" | "env_for" | "masking" | "subset" | "relations" | "routes" | "replay_login" | "logins" | "database" | "oauth_callback_paths") => merge(slot, v),
                    _ => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the fleet with a closed network a project held to roll's products starts, but a
    /// browser task (with the internet) never takes its pages: a required visual review is
    /// refused at save and held of no change, as where no browser runs; an open project keeps it,
    /// and Docker's browser beside the preview takes a closed one's pages.
    #[test]
    fn a_browser_task_takes_no_page_of_code_held_to_roll() {
        let fleet = crate::ports::Can { runtime: "fargate".into(), closed_egress: true, closed_jobs: true, browser: true, browser_beside: false, closed_products: false };
        let docker = crate::ports::Can { runtime: "docker".into(), browser_beside: true, closed_products: true, ..fleet.clone() };
        let mut held = Settings { egress: EgressRule::Roll, visual_review: VisualReviewRule::Required, ..Default::default() };
        held.checks.screenshot = true;
        let refused: Vec<&str> = held.unkept(&fleet).iter().map(|u| u.rule).collect();
        assert_eq!(refused, ["visual_review"], "egress itself keeps on the fleet");
        assert!(!held.required_rules_here(&fleet).iter().any(|r| r == "visual"));
        assert!(held.unkept(&docker).is_empty() && held.required_rules_here(&docker).iter().any(|r| r == "visual"));
        let open = Settings { egress: EgressRule::Open, ..held.clone() };
        assert!(open.unkept(&fleet).is_empty() && open.browser_for(&fleet, true));
        assert!(!open.browser_for(&fleet, false), "a fork's under egress_forks' default isn't taken there either");
    }
    use serde_json::json;

    #[test]
    fn patches_merge_and_production_needs_a_yes() {
        // A point in time for the data: a while back (at most 30 days), or a time.
        assert_eq!(data_at_secs("-24h", 1_000_000), Some(1_000_000 - 86_400));
        assert_eq!(data_at_secs("1970-01-12T00:00:00Z", 1_000_000), Some(950_400));
        for bad in ["-31d", "-0h", "24h", "-5w", "yesterday"] {
            assert_eq!(data_at_secs(bad, 10_000_000), None, "{bad}");
        }
        assert!(Settings::default().patched(&json!({ "data_at": "soon" })).is_err());
        // Widths: up to three different ones a tablet or a wide screen has, kept as `@<width>`.
        assert!(Settings::default().patched(&json!({ "checks": { "widths": [768, 1920] } })).is_ok());
        for bad in [json!([768, 768]), json!([100]), json!([400, 500, 600, 700])] {
            assert!(Settings::default().patched(&json!({ "checks": { "widths": bad } })).is_err(), "{bad}");
        }
        assert_eq!((width_entry("@768"), width_entry("@0768"), width_entry("/pricing")), (Some(768), None, None));
        let s = Settings::default().patched(&json!({ "enabled": true, "github": { "comment": false } })).unwrap();
        assert!(s.enabled && !s.github.comment && s.github.status);
        assert!(Settings::default().patched(&json!({ "secrets": { "base": "production" } })).is_err());
        let p = Settings::default().patched(&json!({ "secrets": { "base": "production", "allow_production": true } })).unwrap();
        assert_eq!(p.secrets.base, "production");
        assert!(Settings::default().patched(&json!({ "nope": 1 })).is_err());
        assert!(Settings::default().patched(&json!({ "env": { "ROLL_X": "1" } })).is_err());
        // A look-alike of a reference is refused wherever a value is taken, never kept as text.
        for like in [" roll://x", "ROLL://x"] {
            assert!(Settings::default().patched(&json!({ "env": { "A": like } })).is_err(), "{like}");
            assert!(Settings::default().patched(&json!({ "replay_login": { "path": "/login", "body": { "password": like } } })).is_err(), "{like}");
        }
        // A sign-in's body is answered with its own values masked (a `$NAME` and a reference
        // stay), and a patch that leaves it out keeps it as it was written.
        let login = Settings::default().patched(&json!({ "replay_login": { "path": "/login", "body": { "user": "$QA_USER", "password": "pw", "otp": "roll://staging/OTP" } } })).unwrap();
        assert_eq!(serde_json::to_value(&login).unwrap()["replay_login"]["body"], json!({ "user": "$QA_USER", "password": "***", "otp": "roll://staging/OTP" }));
        assert_eq!(login.patched(&json!({ "enabled": true })).unwrap().replay_login, login.replay_login);
        // `checks.login`'s steps are one list, read and written back whole: a typed value sent
        // back masked is the one its selector had, and one with nothing to keep is refused.
        let typed = |s: &Settings| s.checks.login.as_ref().unwrap().steps.literals();
        let steps = Settings::default().patched(&json!({ "checks": { "login": { "page": "/login", "steps": [{ "type": ["#user", "qa"] }, { "type": ["#pw", "$PW"] }] } } })).unwrap();
        let again = steps.patched(&json!({ "checks": { "login": { "page": "/login", "steps": [{ "wait": 100 }, { "type": ["#user", "***"] }] } } })).unwrap();
        assert_eq!((typed(&steps), typed(&again), typed(&again.patched(&json!({ "github": { "comment": false } })).unwrap())), (vec!["qa".to_string()], vec!["qa".to_string()], vec!["qa".to_string()]));
        assert!(steps.patched(&json!({ "checks": { "login": { "page": "/login", "steps": [{ "type": ["#other", "***"] }] } } })).is_err(), "nothing was typed on #other");
        // Per-branch variables: checked like `env`, and replaced whole (a removed one goes).
        assert!(Settings::default().patched(&json!({ "env_for": { "feat/*": { "ROLL_X": "1" } } })).is_err());
        let two = Settings::default().patched(&json!({ "env_for": { "feat/*": { "A": "1", "B": "2" } } })).unwrap();
        let one = two.patched(&json!({ "env_for": { "feat/*": { "A": "1" } } })).unwrap();
        assert_eq!(one.env_for["feat/*"].len(), 1);
        // Route budgets too: a route taken out of them goes.
        let two = Settings::default().patched(&json!({ "checks": { "budget": { "routes": { "GET /a": 300, "GET /b": 200 } } } })).unwrap();
        let one = two.patched(&json!({ "checks": { "budget": { "routes": { "GET /b": 200 } } } })).unwrap();
        assert_eq!(one.checks.budget.routes.keys().collect::<Vec<_>>(), ["GET /b"]);
        let r = Settings::default().patched(&json!({ "resources": { "redis:rdb_1": "skip", "nosql:n1": "schema" } })).unwrap();
        assert_eq!(r.mode_of(Kind::Redis, "rdb_1"), None);
        assert_eq!(r.mode_of(Kind::Nosql, "n1"), Some(Mode::Schema));
        assert_eq!(r.mode_of(Kind::Bucket, "b"), Some(Mode::Branch));
        // Structure-only where a kind can't do it: refused, never a silent full copy.
        assert!(Settings::default().patched(&json!({ "resources": { "bucket:b": "schema" } })).is_err());
        // A subset: Postgres only, never the default, its rules checked; a fork's is structure only.
        let sub = Settings::default()
            .patched(&json!({ "resources": { "postgres:p1": "subset" }, "subset": { "postgres:p1": { "percent": 5, "tables": { "public.countries": "all", "public.orders": "where placed > now() - interval '30 days'", "public.log": "none", "public.users": "2.5%" }, "children": { "public.items": ["public.orders"] } } } }))
            .unwrap();
        assert_eq!((sub.mode_of(Kind::Postgres, "p1"), sub.mode_for(Kind::Postgres, "p1", false)), (Some(Mode::Subset), Some(Mode::Schema)));
        let rule = &sub.subset["postgres:p1"];
        assert_eq!([rule.table("public.countries"), rule.table("public.log"), rule.table("public.users"), rule.table("public.other")], [TableRule::All, TableRule::Percent(0.0), TableRule::Percent(2.5), TableRule::Percent(5.0)]);
        assert_eq!(rule.table("public.orders"), TableRule::Where("placed > now() - interval '30 days'".into()));
        for bad in [
            json!({ "resources": { "redis:r1": "subset" } }),
            json!({ "data": "subset" }),
            json!({ "subset": { "nosql:n1": {} } }),
            json!({ "subset": { "postgres:p1": { "percent": 101 } } }),
            json!({ "subset": { "postgres:p1": { "tables": { "orders": "all" } } } }),
            json!({ "subset": { "postgres:p1": { "tables": { "public.orders": "half" } } } }),
            json!({ "subset": { "postgres:p1": { "tables": { "public.orders": "where true; DROP TABLE x" } } } }),
            json!({ "subset": { "postgres:p1": { "children": { "public.items": ["public.orders", "public.orders"] } } } }),
            json!({ "subset": { "postgres:p1": { "children": { "public.items": [] } } } }),
        ] {
            assert!(Settings::default().patched(&bad).is_err(), "{bad}");
        }
        // Relations the database doesn't declare: Postgres only, each side named, as many columns
        // as the other, at most 100, none twice.
        let rel = |from: &str, to: &str| json!({ "from": from, "to": to });
        let with = Settings::default().patched(&json!({ "relations": { "postgres:p1": [rel("public.orders(user_id)", "public.users(id)"), rel(" app.Lines ( order_id , n ) ", "app.Orders(id, n)")] } })).unwrap();
        let (from, to) = with.relations["postgres:p1"][1].sides().unwrap();
        assert_eq!((from.name(), from.columns.clone(), to.to_string()), ("app.Lines".to_string(), vec!["order_id".to_string(), "n".to_string()], "app.Orders(id, n)".to_string()));
        for bad in [
            json!({ "nosql:n1": [rel("a.b(c)", "a.d(e)")] }),
            json!({ "postgres:p1": [rel("orders(user_id)", "public.users(id)")] }),
            json!({ "postgres:p1": [rel("public.orders(user_id)", "public.users")] }),
            json!({ "postgres:p1": [rel("public.orders(user_id, n)", "public.users(id)")] }),
            json!({ "postgres:p1": [rel("public.orders(a, a)", "public.users(id, n)")] }),
            json!({ "postgres:p1": [rel("public.orders(\"x\")", "public.users(id)")] }),
            json!({ "postgres:p1": [rel("public.users(id)", "public.users(id)")] }),
            json!({ "postgres:p1": [rel("public.orders(user_id)", "public.users(id)"), rel("public.orders( user_id )", "public.users(id)")] }),
            json!({ "postgres:p1": (0..=MAX_RELATIONS).map(|i| rel(&format!("public.t{i}(a)"), "public.users(id)")).collect::<Vec<_>>() }),
        ] {
            assert!(Settings::default().patched(&json!({ "relations": bad })).is_err(), "{bad}");
        }
        assert!(Settings::default().patched(&json!({ "checks": { "hide": ["time", ".clock, #ad"] } })).is_ok());
        assert!(Settings::default().patched(&json!({ "masking": { "search:catalog": { "users.email": "email", "users.address.city": "redact", ".ds-logs-2026.11.18-000001.user.email": "redact", "users.contact.email": "keep" } } })).is_ok());
        for bad in [json!({ "users": "redact" }), json!({ "users.email": "hash" }), json!({ "*.email": "redact" }), json!({ ".kibana.email": "redact" })] {
            assert!(Settings::default().patched(&json!({ "masking": { "search:catalog": bad } })).is_err(), "{bad}");
        }
        assert!(Settings::default().patched(&json!({ "checks": { "hide": ["a} body {display:none"] } })).is_err());
        assert!(Settings::default().patched(&json!({ "checks": { "pages": ["/pricing", "admin:/", "admin:/users"] } })).is_ok());
        assert_eq!(page_entry("admin:/users"), Some((Some("admin"), "/users")));
        assert_eq!(page_entry("/a:/b"), Some((None, "/a:/b")));
        for pages in [json!(["Admin:/"]), json!(["admin://evil.example/"]), json!(["pricing"]), json!(["/a\"b"]), json!(["/a", "/a"]), json!(["/1", "/2", "/3", "/4", "/5", "/6", "/7", "/8", "/9", "/10", "/11"])] {
            assert!(Settings::default().patched(&json!({ "checks": { "pages": pages } })).is_err(), "{pages}");
        }
        let schema = Settings::default().patched(&json!({ "data": "schema" })).unwrap();
        assert_eq!(schema.mode_of(Kind::Redis, "rdb_1"), None);
        assert_eq!(schema.mode_of(Kind::Postgres, "prj_1"), Some(Mode::Schema));
        assert_eq!(schema.mode_of(Kind::Stream, "st_1"), Some(Mode::Schema));
        assert!(Settings::default().patched(&json!({ "masking": { "nosql:n1": { "app.users.email": "mask_default()" } } })).is_ok());
        // A digest tells a value to whoever guesses it: refused, and one saved before hides it.
        let hash = json!({ "nosql:n1": { "app.users.phone": "mask_hash('MD5')", "app.users.email": "mask_inner(1, 1)" } });
        assert!(Settings::default().patched(&json!({ "masking": hash })).unwrap_err().to_string().contains("Use mask_default()"));
        let mut stored = serde_json::to_value(Settings::default()).unwrap();
        stored["masking"] = hash;
        let read = Settings::parse(&stored.to_string()).unwrap();
        assert_eq!(json!(read.masking), json!({ "nosql:n1": { "app.users.phone": "mask_default()", "app.users.email": "mask_inner(1, 1)" } }));
        assert!(read.patched(&json!({ "enabled": true })).is_ok(), "and doesn't stop a save");
        assert!(Settings::default().patched(&json!({ "masking": { "postgres:p1": { "a.b.c": "mask_null()" } } })).is_err(), "Postgres takes rules, not functions");
        assert!(Settings::default().patched(&json!({ "masking": { "postgres:p1": { "public.users.email": "email" } } })).is_ok());
        // A path inside a Postgres column's JSON, by its keys; the column itself may be kept.
        assert!(Settings::default().patched(&json!({ "masking": { "postgres:p1": { "public.users.profile.contacts.phone": "phone", "public.users.profile": "keep" } } })).is_ok());
        for (bad, why) in [
            (json!({ "public.users.profile.contacts[].phone": "phone" }), "arrays are walked, not written"),
            (json!({ "public.users.profile.email": "keep" }), "keep is a column's"),
            (json!({ "public.users.profile.email": "email", "public.users.profile": "redact" }), "the column's rule masks all of it"),
            (json!({ "public.users.profile.a.b.c.d.e.f.g.h.i": "redact" }), "too deep"),
        ] {
            assert!(Settings::default().patched(&json!({ "masking": { "postgres:p1": bad } })).is_err(), "{why}");
        }
        assert!(Settings::default().patched(&json!({ "masking": { "nosql:n1": { "app.users.profile.email": "mask_default()" } } })).is_err(), "only Postgres goes inside a column");
        assert!(Settings::default().patched(&json!({ "masking": { "redis:r1": { "a.b.c": "null" } } })).is_err(), "Redis can't mask");
    }
}
