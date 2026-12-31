//! What previews drive. Each is a trait so the engine is tested with fakes, and so roll apps,
//! roll secrets and roll search plug in when they land without the engine changing.

use crate::{Kind, Mode, Preview, ServiceState};
use async_trait::async_trait;
use std::time::Duration;

/// What a branch uses, priced at its product's rates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// Bytes the branch owns (shared parent data excluded where the product can tell).
    pub bytes: i64,
    /// A month of keeping those bytes.
    pub storage_usd_month: f64,
    /// An hour of the product's compute while the preview is in use (0 for storage-only kinds).
    pub active_usd_hour: f64,
    /// What the product billed the branch this month, if it meters branches.
    pub month_to_date_usd: f64,
}

/// A branch as the product made it.
#[derive(Clone, PartialEq)]
pub struct Branched {
    /// The branch's product id.
    pub r#ref: String,
    /// What the product hands out only once (a stream's SASL secret, a queue user's password, a
    /// bucket key's secret), kept with the branch so services can be given it again. Never
    /// returned by the API, nor printed.
    pub kept: Option<String>,
}

impl std::fmt::Debug for Branched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Branched").field("ref", &self.r#ref).field("kept", &self.kept.as_ref().map(|_| "<redacted>")).finish()
    }
}

impl Branched {
    pub fn plain(r#ref: impl Into<String>) -> Branched {
        Branched { r#ref: r#ref.into(), kept: None }
    }
}

/// What [`Brancher::restore`] did.
#[derive(Debug)]
pub enum PutBack {
    /// The branch is as the point left it.
    Done(Branched),
    /// Recorded by the product, carried out when the branch next loads (as the services start):
    /// never asked again.
    Later(Branched),
    /// Final: not put back, and the branch stays as it was (why).
    Not(String),
}

/// What [`Brancher::columns`] fails with when the parent sleeps: reading its columns would wake
/// it (and keep it awake), which suggestions aren't worth.
#[derive(Debug)]
pub struct Asleep;

impl std::fmt::Display for Asleep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("asleep")
    }
}

impl std::error::Error for Asleep {}

/// What [`Brancher::query`] fails with when the product refused the SQL itself (Postgres's
/// error, as it said it): the asker's to fix, not the branch's state.
#[derive(Debug)]
pub struct SqlRefused(pub String);

impl std::fmt::Display for SqlRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SqlRefused {}

/// What [`Brancher::subset_stats`] fails with when the settings name what the parent can't
/// follow (a relation naming a column it doesn't have): the settings' to fix, said as a subset
/// would fail.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// One data product's branches. Every method is idempotent: the engine may call it again after
/// a crash, a timeout or a retry.
#[async_trait]
pub trait Brancher: Send + Sync {
    fn kind(&self) -> Kind;

    /// Branch `parent` as `name` (structure only for [`Mode::Schema`]), or find the branch of
    /// `parent` already named `name` (minting fresh credentials if the product only gives them
    /// out once).
    async fn branch(&self, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched>;

    /// Branch `parent` as `name` holding its structure and the rows `rules` choose, every
    /// foreign key holding and `relations` (the keys the database doesn't declare) followed as
    /// foreign keys are ([`Mode::Subset`]), or find the branch of `parent` already named `name`
    /// and make its rows that subset again (a crash may have left it half copied). Only for a
    /// kind that [`Kind::has_subset_mode`].
    async fn subset(&self, _parent: &str, _name: &str, _rules: &crate::settings::SubsetRule, _relations: &[crate::settings::Relation]) -> anyhow::Result<Branched> {
        anyhow::bail!("a {} branch can't be a subset", self.kind().as_str())
    }

    /// Once a [`Self::subset`] branch's rows are final (masked, when its rules mask any): make
    /// what the product derives from rows, from those rows only (Postgres refreshes the
    /// materialized views its parent has populated, never before masking, which would run each
    /// view's query over the rows as they were).
    async fn settle(&self, _parent: &str, _branch: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Make `branch` the parent's current state again. Its ref may be new.
    async fn reset(&self, parent: &str, branch: &str, kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched>;

    /// A copy-on-write branch of the preview's own `branch` (masked, as it is now) named `name`,
    /// or the one already named so: an earlier push's data as its head left it. `None` from a
    /// product that can't branch a branch (the earlier push then shares the preview's branch).
    async fn snapshot(&self, _parent: &str, _branch: &str, _name: &str) -> anyhow::Result<Option<Branched>> {
        Ok(None)
    }

    /// The locks other sessions hold now on `branch`'s tables, `(table, mode)` (Postgres's
    /// `pg_locks` names, `AccessExclusiveLock`…), sampled while the release runs so its strongest
    /// is said (PlanetScale's safe migrations). Empty where the product has none to say.
    async fn locks(&self, _parent: &str, _branch: &str) -> anyhow::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }

    /// Whether masked branches can come from one masked base per parent (Neon's anonymized
    /// branches): [`Self::branch_from`] a branch of the parent the engine masked once, and
    /// [`Self::children`] to know when an old base is no longer used.
    fn branches_from_base(&self) -> bool {
        false
    }

    /// A masked base's branch of `parent` named `name`, made (or found again after a crash): one
    /// nobody connects to, so with no credentials of its own (where a product's credentials
    /// would take what its branches need, as Postgres's role takes the tables it's given).
    async fn make_base(&self, parent: &str, name: &str) -> anyhow::Result<Branched> {
        self.branch(parent, name, Mode::Branch).await
    }

    /// A branch named `name` of `from`, itself a branch of `parent` (a masked base): copy-on-write,
    /// with credentials of its own, as [`Self::branch`] makes one.
    async fn branch_from(&self, _parent: &str, _from: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<Branched>> {
        Ok(None)
    }

    /// How many branches `branch` has (a masked base still in use has some).
    async fn children(&self, _parent: &str, _branch: &str) -> anyhow::Result<usize> {
        Ok(0)
    }

    /// Whether [`Self::restore`] can put a branch back: restore points keep only these products'.
    fn restores(&self) -> bool {
        false
    }

    /// Whether a restore point goes back only into the very branch it was saved from (put back
    /// from that branch's own history: NoSQL, Redis; or from a copy only that branch can be reset
    /// to: search), so a reset that makes a new branch drops it.
    fn points_need_their_branch(&self) -> bool {
        false
    }

    /// Put `branch` back as `point` (a [`Self::snapshot`] of it) left it, in place where the
    /// product can (its ref and credentials kept). `None` where it can't. An error is tried
    /// again at the next converge; [`PutBack::Not`] is final.
    async fn restore(&self, _parent: &str, _branch: &str, _kept: Option<&str>, _point: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        Ok(None)
    }

    /// Delete a [`Brancher::snapshot`] of branch `from` named `name`. By default as a branch of
    /// `parent` (Postgres: a branch of the project); a product whose branch guard checks the
    /// direct parent checks `from` instead.
    async fn delete_snapshot(&self, parent: &str, _from: &str, snapshot: &str, _kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        self.delete(parent, snapshot, name).await
    }

    /// [`Brancher::branch`] from the parent as it was at `at` (unix seconds), where the product
    /// keeps history: `None` from one that doesn't (the caller branches as of now and says so).
    async fn branch_at(&self, _parent: &str, _name: &str, _mode: Mode, _at: i64) -> anyhow::Result<Option<Branched>> {
        Ok(None)
    }

    /// [`Brancher::reset`] to the parent as it was at `at`, the same way.
    async fn reset_at(&self, _parent: &str, _branch: &str, _kept: Option<&str>, _name: &str, _mode: Mode, _at: i64) -> anyhow::Result<Option<Branched>> {
        Ok(None)
    }

    /// Delete `branch`, which must be the child of `parent` named `name` (anything else is
    /// refused). Ok when it's already gone. Never touches `parent`.
    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()>;

    /// Before `branch` is deleted or reset: revoke the credentials it handed out (`kept`), for a
    /// product that keeps a deleted branch restorable with them (roll search's restore window).
    /// Ok when they're already gone. Nothing by default.
    async fn retire(&self, _parent: &str, _branch: &str, _kept: Option<&str>) -> anyhow::Result<()> {
        Ok(())
    }

    /// The pages using `branch` are served from `urls` now (the preview's services' URLs and its
    /// earlier pushes' pinned ones; an earlier push with a copy of its own, its own URLs): a
    /// product whose branch answers browsers itself lets those pages call it, and no others but
    /// its parent's (roll search's browser keys: the branch's allowed origins; it reads each URL's
    /// origin, and skips what isn't one), and follows what its parent changed since. Called once
    /// the services are deployed, every pass, so it must change nothing when nothing moved; a
    /// failure is a problem on the preview, never a failed pass. Nothing by default.
    async fn serve(&self, _parent: &str, _branch: &str, _kept: Option<&str>, _urls: &[String]) -> anyhow::Result<()> {
        Ok(())
    }

    /// How a service reaches the branch, as environment variables (`DATABASE_URL`, …). Read
    /// fresh for every deploy: nothing here is stored.
    async fn connect(&self, parent: &str, branch: &str, kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>>;

    async fn usage(&self, parent: &str, branch: &str) -> anyhow::Result<Usage>;

    /// The branch of `parent` named `name`, if one exists (a branch made just before a crash,
    /// whose ref was never recorded).
    async fn find(&self, _parent: &str, _name: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    /// The [`Self::snapshot`] of the preview's branch `from` named `name`, if one exists (a copy
    /// a crash left behind). By default a branch of `from` itself, as Redis, NoSQL, buckets and
    /// search make one; a product whose copies are branches of `parent` (Postgres: the project's)
    /// looks there instead. Never `from` itself, nor `parent`.
    async fn find_snapshot(&self, _parent: &str, from: &str, name: &str) -> anyhow::Result<Option<String>> {
        self.find(from, name).await
    }

    /// Mask columns of a branch (its parent stays as it is): NoSQL adds them to the branch's read
    /// policy, Postgres rewrites them in the branch (`crate::mask`), search rewrites the fields in
    /// the branch's documents. `kept` is what branching kept (a search branch's credentials).
    /// `salt` is the project's ([`crate::store::Store::mask_salt`]): what a rule that hashes is
    /// keyed by. `relations` are keys the database doesn't declare (Postgres carries a key's rule
    /// along them as along its foreign keys). Products that can't, refuse.
    async fn mask(&self, _parent: &str, _branch: &str, _kept: Option<&str>, _columns: &std::collections::BTreeMap<String, String>, _relations: &[crate::settings::Relation], _salt: &crate::mask::Salt) -> anyhow::Result<()> {
        anyhow::bail!("this product's branches can't mask columns")
    }

    /// What's wrong with masking `columns` of `parent` that only the product can tell (a NoSQL
    /// mask on a key column, which makes its table unreadable): one line each, none when fine.
    async fn mask_problems(&self, _parent: &str, _columns: &std::collections::BTreeMap<String, String>) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Puts what `parent` itself hides into `columns` (a branch's masks), for a product whose
    /// databases mask columns of their own (NoSQL): a branch never shows more than the database it
    /// comes from. A column both name gets a mask that hides what both hide. Answers the columns
    /// that hide more than `columns` said.
    async fn hide_as_parent(&self, _parent: &str, _columns: &mut std::collections::BTreeMap<String, String>) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// The preview has been idle a while: drop what the branch keeps for a quick start (a
    /// Postgres branch's local data directory, to object storage). Its next use brings it back.
    async fn idle(&self, _parent: &str, _branch: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Credentials for a branch that has none recorded (one made before the product handed any
    /// out): `None` from products whose branches need none.
    async fn credentials(&self, _parent: &str, _branch: &str, _name: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    /// The parent's columns (or a search cluster's fields) with their types, at most `max`, for
    /// mask suggestions ([`crate::mask::suggest`]). None from products without columns to mask.
    /// A parent that sleeps isn't woken for it: [`Asleep`].
    async fn columns(&self, _parent: &str, _max: usize) -> anyhow::Result<Vec<crate::mask::Column>> {
        Ok(Vec::new())
    }

    /// What the parent's catalog says for a subset's estimate under `rules` and `relations`
    /// ([`crate::subset`]): its tables' and foreign keys' statistics (each relation among the
    /// keys), and the planner's estimate for each `where`, never a scan of its rows. `None` from
    /// products without a subset mode. A parent that sleeps isn't woken for it: [`Asleep`]; a
    /// relation the subset would refuse is [`Refused`].
    async fn subset_stats(&self, _parent: &str, _rules: &crate::settings::SubsetRule, _relations: &[crate::settings::Relation]) -> anyhow::Result<Option<crate::subset::Stats>> {
        Ok(None)
    }

    /// [`Brancher::columns`] read on `branch` of the parent, just made from it (so the parent's
    /// columns, without waking a parent that sleeps): what's masked by default comes from here.
    /// The parent's, where the product reads those without waking anything.
    async fn branch_columns(&self, parent: &str, _branch: &str, _kept: Option<&str>, max: usize) -> anyhow::Result<Vec<crate::mask::Column>> {
        self.columns(parent, max).await
    }

    /// The parent's schema and the branch's, one line per object, for [`crate::schema::diff`].
    /// `None` from products without a schema to compare.
    async fn schema(&self, _parent: &str, _branch: &str) -> anyhow::Result<Option<(Vec<String>, Vec<String>)>> {
        Ok(None)
    }

    /// The branch's schema alone, as [`Brancher::schema`] reads it: kept as the branch is made, so
    /// the changes shown later are the change's ([`crate::schema::diff_since`]). Never reads the
    /// parent (no compute of production's started for it).
    async fn branch_schema(&self, _parent: &str, _branch: &str) -> anyhow::Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// A look at the branch's data as its own role, read-only: its tables (`table: None`), or a
    /// table's first [`crate::BROWSE_ROWS`] rows. `None` where the product has no way to show it
    /// here yet.
    async fn browse(&self, _parent: &str, _branch: &str, _table: Option<&str>) -> anyhow::Result<Option<crate::Browse>> {
        Ok(None)
    }

    /// `sql` on the branch, signed in as its own role (what its code runs as; never a superuser,
    /// never another branch's), writes and all, within [`crate::QUERY_ROWS`],
    /// [`crate::QUERY_BYTES`] and [`crate::QUERY_MS`]. SQL the product refuses is a
    /// [`SqlRefused`]. `None` where the product has no way to run it here.
    async fn query(&self, _parent: &str, _branch: &str, _sql: &str) -> anyhow::Result<Option<crate::BranchQuery>> {
        Ok(None)
    }
}

/// A bot a person may ask about a preview ([`Source::askable_bots`]): a row of roll code's
/// mention list.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct AskableBot {
    /// How a comment names it: `rev`, or `ada/rev` for a person's own bot.
    pub name: String,
    /// Whose bot it is (the owner's name), with its handle what draws its face.
    pub owner: String,
    pub display_name: String,
    pub role: String,
    /// Its generated face (`{kind, seed, color}`), as roll code's mention list answers it.
    pub avatar: serde_json::Value,
    /// How many things it's working on now.
    pub busy: u64,
    /// Why a turn of it would hold now ("paused", "emergency stop is on"), if it would.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
}

/// What asking a bot did ([`Source::ask_bot`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BotAsked {
    /// The comment on the change that asks (`cmt_…`).
    pub comment: String,
    /// The bot as the comment names it.
    pub bot: String,
    /// The bot's session on the change and the turn the comment queued (or steers).
    pub session: String,
    pub turn: String,
    /// Where the change's conversation is shown, when the source has a page for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The same `key` again: nothing new was posted.
    #[serde(skip)]
    pub again: bool,
}

/// The names a person goes by where a change's author is written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Names {
    /// Their roll handle (empty: not known).
    pub handle: String,
    /// The login of each GitHub account linked to them. roll's accounts link no other host's.
    pub github: Vec<String>,
    /// Their own roll code owner (`own_…`), if they have one: whom a review request names
    /// ([`Source::review_asked`]). Never their handle alone: an owner of that name may be
    /// someone else's.
    pub owner: Option<String>,
}

impl Names {
    /// All of them: the handle, then the GitHub logins.
    pub fn all(&self) -> Vec<String> {
        std::iter::once(self.handle.clone()).filter(|h| !h.is_empty()).chain(self.github.iter().cloned()).collect()
    }
}

/// A change (or branch) as previews see it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeInfo {
    pub id: String,
    /// `owner/name`.
    pub repo: String,
    pub number: i64,
    pub title: String,
    /// The git branch it was pushed as.
    pub branch: Option<String>,
    /// The branch its host's merge request is into, when that isn't its repo's default branch
    /// (roll code's `base_branch`: a stack's lower branch, a release branch). Its preview compares
    /// with that branch's preview when the project has one (docs/previews.md, "Pull requests into
    /// another branch").
    pub base_branch: Option<String>,
    pub head: String,
    pub open: bool,
    /// In roll code's merge queue, waiting to land (`queued`).
    pub queued: bool,
    pub draft: bool,
    /// Its labels (`preview` asks for one, `no-preview` skips it, as the title words do).
    pub labels: Vec<String>,
    pub trusted: bool,
    /// A writer approved running the current head (roll code's `approve-run`).
    pub approved: bool,
    /// Who opened it (roll code's `author`): not the one to accept its visual change.
    pub author: String,
    /// Who opened its merge request as its host checked: the login on `host` (roll code's
    /// `github_author`, any host's despite the name; never roll's own App). `author` is the
    /// change's own word (an API body, a pushed commit's author name), so only this one lets
    /// `skip_authors` release `required` rules. A person in roll is this login only on GitHub
    /// ([`ChangeInfo::github_login`]).
    pub verified_author: Option<String>,
    /// The host of the merge request it came from (roll code's `origin.host`: `github`, `gitlab`,
    /// `bitbucket`, …), None for a change made in roll.
    pub host: Option<String>,
    /// `author` is the name its host shows for whoever opened its merge request (or the host's
    /// own name, `gitlab`, before roll read them), a name on that host rather than the change's
    /// own word ([`ChangeInfo::own_author`]).
    pub author_from_host: bool,
    pub github_pr: Option<i64>,
    /// Its repo's roll code owner (`own_…`): who may write to it (roll code's bar for a landing
    /// decision, as accepting regressions is).
    pub owner_id: String,
    /// The page its description says it's about: the word of its `Preview:` line
    /// ([`crate::page::in_description`]), as written (its author's text: not checked, and a
    /// fork's counts only while its head may run).
    pub description_page: Option<String>,
}

impl ChangeInfo {
    /// Whether running this head is allowed: roll code's rule for untrusted changes.
    pub fn may_run(&self) -> bool {
        self.trusted || self.approved
    }

    /// Its opener's GitHub login: `verified_author` when its merge request is a GitHub pull
    /// request. Another host's login names someone on that host, who may not be the person
    /// whose GitHub login is the same, and roll's accounts link no other host: it names nobody.
    pub fn github_login(&self) -> Option<&str> {
        self.verified_author.as_deref().filter(|_| self.host.as_deref() == Some("github"))
    }

    /// Its author as the change's own word (a roll handle, an API body's name, a pushed commit's
    /// author), not a name its host showed for its opener.
    pub fn own_author(&self) -> Option<&str> {
        (!self.author_from_host).then_some(self.author.as_str())
    }
}

/// A service a repo runs in a preview (`roll.toml` `[preview]` until roll apps lands).
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceSpec {
    pub name: String,
    /// The folder of its repo its `build` and `run` run in (`[[preview.services]]`' `dir`, its
    /// `watch` already made relative to the repo's root). None: the root.
    pub dir: Option<String>,
    pub image: String,
    /// The repo's own Dockerfile (`roll.toml` `dockerfile`, relative to `dir`), built once per
    /// revision into the image its starts run from, instead of `image` and `build`: `image` is
    /// empty then, and `run` may be (the image's own command).
    pub dockerfile: Option<String>,
    /// Run once per revision, its result kept as an image a start runs `run` from (`roll.toml`
    /// `build`; [`crate::runtime::Runtime`]). None: `run` does everything at each start.
    pub build: Option<String>,
    /// Its repo says the build writes only inside its tree (`roll.toml` `build_keeps = "tree"`):
    /// what a runtime that keeps only the tree needs to keep it.
    pub build_in_tree: bool,
    /// Its repo says the build reads only the project's variables (`roll.toml` `build_env =
    /// "project"`): one build of a revision is every preview's of the project
    /// ([`crate::runtime::Runtime`]; docs/previews.md, "Builds shared across previews").
    pub build_for_project: bool,
    pub run: String,
    /// Where its app listens; 0 for a `worker`.
    pub port: u16,
    /// A background process beside the preview's web services (`roll.toml` `worker = true`): no
    /// port, no health path, no host or URL, and it's started and slept with them
    /// ([`crate::runtime::Runtime`]; docs/previews.md, "Workers").
    pub worker: bool,
    pub memory_mb: u32,
    pub cpus: f64,
    pub env: Vec<(String, String)>,
    /// A path that answers 2xx/3xx once the service works (`roll.toml` `health`).
    pub health: Option<String>,
    /// A page loaded before a push keeps reaching that push (`roll.toml` `skew_protection`).
    pub skew_protection: bool,
    /// Page states its screenshots reach, from its `roll.toml` (`[[preview.states]]`).
    pub states: Vec<crate::settings::StateRule>,
    /// More of its own pages, and selectors blanked in screenshots, from its `roll.toml`.
    pub pages: Vec<String>,
    pub hide: Vec<String>,
    /// The paths whose change rebuilds it (`roll.toml` `watch`); empty: every push does.
    pub watch: Vec<String>,
}

/// A screenshot of a service's page, and how fast it loaded when the backend could time it.
/// Serialised (its PNGs as base64) when it's taken on the node a roll apps instance runs on.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Shot {
    #[serde(with = "png_b64")]
    pub png: Vec<u8>,
    pub speed: Option<crate::PageSpeed>,
    pub health: Option<crate::PageHealth>,
    pub a11y: Option<crate::PageA11y>,
    /// The same page at a phone's width, when the backend took one.
    #[serde(with = "png_b64::opt")]
    pub phone: Option<Vec<u8>>,
    /// The project's other pages (`checks.pages`) the backend took, in the same session.
    pub pages: Vec<PageShot>,
    /// The first page's visible text, as the browser read it (`page_text`).
    pub text: Option<String>,
    /// Its own links that are broken (`PageLinks::parse`).
    pub links: Option<crate::PageLinks>,
    /// The service's API operations (`GET /users/{id}`, sorted), from its OpenAPI document.
    pub api: Option<Vec<String>>,
    /// The notes' elements it cropped ([`ShotOptions::crops`]), by note: PNGs of at most
    /// [`crate::store::CROP_MAX`] bytes. A note whose element wasn't found is left out.
    #[serde(with = "png_b64::pairs")]
    pub crops: Vec<(String, Vec<u8>)>,
    /// What its pages served (a path, its bytes), for the engine to look for the preview's secret
    /// values in ([`crate::served_secrets`]); never kept.
    #[serde(default, with = "png_b64::pairs")]
    pub bodies: Vec<(String, Vec<u8>)>,
    /// What its sign-in said (`checks.login`): "signed in", or the step it stopped at.
    #[serde(default)]
    pub login: Option<String>,
    /// What it left out (pages past a run's ten, stories it didn't take).
    #[serde(default)]
    pub skipped: crate::Skipped,
    /// How long its containers ran, together (Chromium's, the other browsers', the stories'),
    /// each of [`crate::runtime::BROWSER_GIB`]: what it costs.
    #[serde(default)]
    pub container_ms: u64,
    /// A flows' run asked for its coverage ([`ShotOptions::coverage`]): what each flow ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage: Vec<crate::coverage::Ran>,
    /// A flows' run asked to record ([`ShotOptions::record`]): each failed flow's recording, as the
    /// page gave it (cleaned only as it's kept: [`crate::recording::flow_run`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<crate::recording::FlowTake>,
}

/// PNG bytes as base64 in JSON (a [`Shot`] from another node).
mod png_b64 {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        B64.decode(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }

    pub mod opt {
        use super::*;

        pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
            match v {
                Some(b) => s.serialize_some(&B64.encode(b)),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
            Option::<String>::deserialize(d)?.map(|t| B64.decode(t).map_err(serde::de::Error::custom)).transpose()
        }
    }

    pub mod pairs {
        use super::*;

        pub fn serialize<S: Serializer>(v: &[(String, Vec<u8>)], s: S) -> Result<S::Ok, S::Error> {
            s.collect_seq(v.iter().map(|(k, b)| (k, B64.encode(b))))
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, Vec<u8>)>, D::Error> {
            Vec::<(String, String)>::deserialize(d)?.into_iter().map(|(k, t)| Ok((k, B64.decode(t).map_err(serde::de::Error::custom)?))).collect()
        }
    }
}

/// A push to a branch of a roll apps service built from a Git URL that none of its environments
/// follows (roll apps' push hook, checked against the repository before it's handed on): the
/// branch's preview is made or moved to `sha`, or goes when `sha` is `None` (the branch was
/// deleted). It may come more than once for the same sha.
#[derive(Clone, Debug, PartialEq)]
pub struct GitPush {
    /// The roll apps service (`svc_…`).
    pub service: String,
    pub url: String,
    pub branch: String,
    pub sha: Option<String>,
    /// The push's commit message (`[skip preview]` in it skips one).
    pub message: String,
    /// Who pushed or acted, as the provider says (GitHub's `sender.login`): untrusted text, for
    /// `skip_authors` only (a dependency bot's branch push makes no preview), never for trust.
    pub pusher: Option<String>,
    /// The pull request the push is of (GitHub's `pull_request`, GitLab's merge request events),
    /// every claim checked against the repository's refs by roll apps first. A fork's is
    /// `branch: "pull/<n>"`; a same-repo one names its real branch. `sha: None` with a pull: it
    /// closed.
    pub pull: Option<GitPull>,
}

/// What a Git URL service's preview says on its repository ([`Source::git_report_body`]).
#[derive(Clone, Debug, PartialEq)]
pub struct GitReportBody {
    /// The commit status (`pending`, `success`, `failure`; `None`: no status, e.g. deleted).
    pub state: Option<String>,
    pub description: String,
    /// The service's URL (plain: never the access token) or roll's dashboard.
    pub target_url: Option<String>,
    /// The pull request's comment, edited in place.
    pub comment: String,
}

/// Posts a Git URL service's preview where its code lives (rolld: roll apps' GitHub App
/// connection, a short-lived token for that one repository; never the service's git login).
/// `Ok(false)` / `Ok(None)`: the service isn't connected, so nothing was posted.
#[async_trait]
pub trait GitReport: Send + Sync {
    /// The commit status `roll/preview` on `sha`.
    async fn status(&self, service: &str, sha: &str, state: &str, description: &str, target_url: Option<&str>) -> anyhow::Result<bool>;
    /// Pull request `number` of `repo` (`owner/name`)'s comment, `existing` edited in place (made
    /// again if it's gone): its id. Nothing (`None`) when the service is connected to another
    /// repository now: a number and a comment id are that repository's.
    async fn comment(&self, service: &str, repo: &str, number: u64, body: &str, existing: Option<u64>) -> anyhow::Result<Option<u64>>;
}

/// rolld's gate, asked what it would decide for a request to another product (rolld:
/// roll-access's `Access::acting_may`, the one evaluator). What a previews route that writes into
/// roll code asks before it does, so previews keeps no rule of its own about who writes a repo:
/// the catalogue's row for roll code's route says the action, the gate resolves the repo, and a
/// person's token is held within their session exactly where the gate holds it.
#[async_trait]
pub trait Gate: Send + Sync {
    /// Whether grant `grant` (its id), as it's stored now, may make `method path` itself: allowed
    /// outright (an `ask` is a no). `agent`: the request it's asked for was an agent's
    /// (`roll_auth::AgentCall`), so the policy's agent rules hold this too.
    async fn may(&self, grant: &str, agent: bool, method: &str, path: &str) -> bool;
}

/// A pull request of a Git URL service's repository, as roll apps hands it on.
#[derive(Clone, Debug, PartialEq)]
pub struct GitPull {
    pub number: u64,
    /// Untrusted text from the pull request: shown as plain words only, at most 200 characters.
    pub title: String,
    /// The pull request's page, built by roll apps from the provider's host and the number.
    pub url: String,
    /// From another repository (its head repo isn't the base's): it runs only once approved.
    pub fork: bool,
    /// Who opened it, as the provider says (GitHub's `user.login`): untrusted text, for
    /// `skip_authors` only, never for trust.
    pub author: Option<String>,
}

/// A note's element to crop in a screenshot run: its page and its selector, both checked.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CropAsk {
    pub note: String,
    pub path: String,
    pub selector: String,
    /// As the reviewer saw it: their viewport, and their steps on the page first.
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub steps: Vec<crate::settings::Step>,
    /// In this engine ([`crate::settings::BROWSERS`]) rather than Chromium's: the other browsers'
    /// run takes it.
    #[serde(default)]
    pub browser: Option<String>,
}

/// What a screenshot run takes: the project's other pages, and what it blanks first.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ShotOptions {
    pub pages: Vec<String>,
    pub hide: Vec<String>,
    /// The first service's OpenAPI document's path (`checks.openapi`), read in the same session.
    pub openapi: Option<String>,
    /// The first service's GET paths to time (`checks.endpoints`).
    pub endpoints: Vec<String>,
    /// The first service's page states (`checks.states`), by name: `state:<name>` in `pages`.
    pub states: Vec<crate::settings::StateRule>,
    /// The project's flows on this service, replayed in a flows' run: each checkpoint a page,
    /// `flow:<name>.<n>` in `pages` (`@<engine>` after it in another engine).
    pub flows: Vec<crate::flows::FlowRun>,
    /// More browsers the first page is taken in (`checks.browsers`): `browser:<name>` pages.
    pub browsers: Vec<String>,
    /// The open notes' elements to crop in the first service's run (Vercel's comments show what
    /// they're about), at most [`crate::store::CROPS_PER_RUN`].
    pub crops: Vec<CropAsk>,
    /// Where the service serves Storybook (`/`, `/storybook/`; `checks.storybook`): its stories
    /// are taken too, each a page (`story:<id>`).
    pub stories: Option<String>,
    /// The first page's modes (`checks.modes`): `mode:<name>` in `pages`.
    pub modes: Vec<crate::settings::ModeRule>,
    /// The paths the change touched since the default branch, for its stories (`stories`): the
    /// ones it touched are taken first.
    #[serde(default)]
    /// Story ids to take before the rest (a default branch's preview: those the project's open
    /// changes took and it hasn't, so each has a main to be compared with).
    pub stories_first: Vec<String>,
    /// How many containers take the stories side by side (`checks.story_runs`; 0 is 1).
    #[serde(default)]
    pub story_runs: usize,
    pub changed: Vec<String>,
    /// The app's sign-in before the pages (`checks.login`, a trusted preview's), its typed
    /// variables resolved.
    #[serde(default)]
    pub login: Option<Login>,
    /// Only `pages`: the first page's checks and phone width aren't taken (a flows' run on a
    /// copy of the data, beside the run that takes them).
    #[serde(default)]
    pub pages_only: bool,
    /// The engine a flows' run replays its flows in, when not Chromium (`checks.flow_browsers`:
    /// `firefox`, `webkit`): its pages are `flow:<name>.<n>@<engine>`, and nothing else is taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// The most it may take (ms), under its own budget: a flows' run's, what's left of its
    /// screenshot run's flows' time ([`crate::flows::FLOWS_STAGE`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within_ms: Option<u64>,
    /// A Chromium flows' run on main's preview: each flow's V8 coverage, mapped to the files its
    /// scripts' source maps name ([`Shot::coverage`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coverage: bool,
    /// A Chromium flows' run whose failed flows' recordings roll may keep (a preview that keeps
    /// sessions' recordings, not main's): each failed flow's recording ([`Shot::recordings`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub record: bool,
    /// A roll apps service's view to run in instead of its environment's live instance (a flows
    /// run on copies of the data: roll apps' `PUT …/views/{name}`), shut in on its holder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

/// A screenshot run's sign-in (`checks.login`) with its `$NAME`s in place: it may hold a
/// password, so it goes to the browser only through its own container's stdin, and `Debug`
/// says only its page.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Login {
    pub page: String,
    pub steps: Vec<crate::settings::Step>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").field("page", &self.page).field("steps", &self.steps.len()).finish_non_exhaustive()
    }
}

/// One more page of a [`Shot`]: its path, its PNG, and what went wrong while it loaded.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PageShot {
    pub path: String,
    #[serde(with = "png_b64")]
    pub png: Vec<u8>,
    pub errors: u32,
    /// What its session found besides the picture.
    pub report: crate::PageReport,
}

/// The GitHub repository a repo mirrors ([`Source::github_repo`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubRepo {
    /// `owner/name`, which a rename hands on.
    pub full_name: String,
    /// GitHub's ids for the repository and its owner (`repository_id`, `repository_owner_id`),
    /// which it never does: `None` on a link from before roll kept them.
    pub ids: Option<(u64, u64)>,
}

/// roll code, as previews read it and report to it.
#[async_trait]
pub trait Source: Send + Sync {
    /// The open (and queued) changes of `repo` (`owner/name`).
    async fn open_changes(&self, repo: &str) -> anyhow::Result<Vec<ChangeInfo>>;
    /// A change by id, whatever its state (`None`: deleted).
    async fn change(&self, id: &str) -> anyhow::Result<Option<ChangeInfo>>;
    /// The change of `repo` people call `#number`: the one its host's merge request `number`
    /// became, else the change roll numbered so that isn't a merge request's. Whatever its state
    /// (`None`: no such change).
    async fn change_called(&self, _repo: &str, _number: i64) -> anyhow::Result<Option<ChangeInfo>> {
        Ok(None)
    }
    /// Whether change `id` is worth trying against main's preview unasked: roll code's receipt
    /// doesn't call it low risk.
    async fn risky(&self, _id: &str) -> bool {
        false
    }
    /// Where change `id` is shown: its merge request on its host, else its page in roll (`None`:
    /// not known here).
    async fn change_url(&self, _id: &str) -> Option<String> {
        None
    }
    /// Whether `a` and `b` (`owner/name`) are one repo: a canvas keeps the name a repo was put on
    /// it by, and a change has the repo's name now.
    fn same_repo(&self, a: &str, b: &str) -> bool {
        a == b
    }
    /// The changeset at the head of `branch` (`None`: the default branch). `None` if it doesn't
    /// exist.
    async fn head(&self, repo: &str, branch: Option<&str>) -> anyhow::Result<Option<String>>;
    /// The services `repo` runs at `revision`.
    async fn services(&self, repo: &str, revision: &str) -> anyhow::Result<Vec<ServiceSpec>>;
    /// What a service's screenshots take beyond its first page from its repo at `revision`
    /// (`<root>/roll.toml`'s `[app.previews.screenshots]`: a service on roll apps, whose `[app]`
    /// describes it). `None`: nothing there.
    async fn screenshots(&self, _repo: &str, _revision: &str, _root: &str) -> anyhow::Result<Option<code_preview::config::Screenshots>> {
        Ok(None)
    }
    /// The `[preview]` roll suggests for `repo`, read on its default branch's head
    /// ([`crate::suggest::for_tree`]: files only, nothing run). `None`: not known here.
    async fn suggest(&self, _repo: &str) -> anyhow::Result<Option<crate::suggest::RepoSuggestion>> {
        Ok(None)
    }
    /// The paths `head` of `repo` changes since it left the default branch (`None`: not known,
    /// which the path filters take as a match).
    async fn paths(&self, _repo: &str, _head: &str) -> anyhow::Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// The paths that differ between changesets `from` and `to` of `repo` (`None`: not known,
    /// which the path filters take as a push that counts).
    async fn paths_between(&self, _repo: &str, _from: &str, _to: &str) -> anyhow::Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// The files that differ between changesets `from` and `to` of `repo`, each with whether it was
    /// changed in place rather than added, deleted or renamed: what picks the flows' runs a
    /// change's push replays (docs/previews.md, "Flows picked by what a change's code reaches").
    /// `None`: not known, which replays them all.
    async fn files_between(&self, _repo: &str, _from: &str, _to: &str) -> anyhow::Result<Option<Vec<(String, bool)>>> {
        Ok(None)
    }
    /// File `path` of `repo` at `revision`, if it's a file there no longer than `max` bytes
    /// (`None`: not, or not known): what a change's push changed in a file its flows' scripts name
    /// is read from it (docs/previews.md, "Flows picked by what a change's code reaches").
    async fn file_at(&self, _repo: &str, _revision: &str, _path: &str, _max: usize) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }
    /// Where `head` of `repo` left the default branch (`None`: not known).
    async fn merge_base(&self, _repo: &str, _head: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Where `head` of `repo` left `branch` (`None`: not known, the branch's no longer there): a
    /// change into another branch than the default one is compared with that branch's preview
    /// where it left it.
    async fn merge_base_on(&self, _repo: &str, _head: &str, _branch: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// `repo`'s default branch (`None`: not known).
    async fn default_branch(&self, _repo: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Of `changes`, those that ask the person whose roll code owner is `owner` (`own_…`) for a
    /// review of their current head and haven't had it (roll code's review requests,
    /// docs/code/reviews.md): what `GET /v1/previews?for=me` lists as waiting on their review. One
    /// read for them all, never one per change.
    async fn review_asked(&self, _changes: &[String], _owner: &str) -> anyhow::Result<std::collections::HashSet<String>> {
        Ok(Default::default())
    }
    /// The feedback left on the change's preview pages (its feedback reviews, not dismissed),
    /// oldest first.
    async fn feedback(&self, _change: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
        Ok(Vec::new())
    }
    /// [`Source::feedback`] for many changes at once, by change (one without notes may be left
    /// out): one batched read where the source has one (roll code's
    /// `Db::preview_note_reviews`), for a list's note counts and a project's notes. Otherwise one
    /// by one, as here.
    async fn feedback_of(&self, changes: &[String]) -> anyhow::Result<std::collections::HashMap<String, Vec<crate::notes::Note>>> {
        let mut by = std::collections::HashMap::new();
        for change in changes {
            by.insert(change.clone(), self.feedback(change).await?);
        }
        Ok(by)
    }
    /// A comment on the change (a `comment` review) with `body`, made as `by`: a resolve said as
    /// the note's reply, a guest's note. `outside`: its words are someone's outside the team (a
    /// guest's), marked so on the review (MCP's lockdown withholds them). Its review's id; `None`
    /// where this source can't.
    async fn comment(&self, _change: &str, _body: &str, _by: &str, _outside: bool) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// The bots `asker` may ask on the change: roll code's own mention list's bots there
    /// (`GET /v1/code/repos/{owner}/{repo}/mentionable`), by roll code's rule for whose mention
    /// summons which bot, read now. None where this source has no bots.
    async fn askable_bots(&self, _change: &str, _asker: &roll_auth::SignedIn) -> crate::Result<Vec<AskableBot>> {
        Ok(Vec::new())
    }
    /// `asker`'s comment on the change's conversation that asks `bot` (`@bot` then `text`), posted
    /// through roll code's own comment path as them, so the mention wakes the bot as one typed
    /// there does (its durable inbox, never an event). roll code decides who may: a person who
    /// can write the change's repo, naming a bot their mention summons. The same `key` again
    /// answers the comment it made then.
    async fn ask_bot(&self, _change: &str, _asker: &roll_auth::SignedIn, _bot: &str, _text: &str, _key: Option<&str>) -> crate::Result<BotAsked> {
        Err(crate::Error::Conflict("no bots to ask here".into()))
    }
    /// Whether signed-in `person`, on their session, may make roll code's own route for `what` on
    /// the change themselves: roll code's rule for a person writing the change's repo, read now
    /// ([`crate::engine::Engine::person_writes_code`]). No where this source can't say.
    async fn person_writes(&self, _change: &str, _person: &roll_auth::SignedIn, _what: crate::engine::CodeWrite) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// A work item on the change's repo (roll code's issues: what an agent can claim) with
    /// `title`, `body` and `labels`, `outside` when its words are someone's outside the team: its
    /// number and where it's shown. On a repo mirrored to GitHub, the team's words open an issue
    /// there instead (which becomes the repo's work item); someone's outside the team's stay a
    /// work item in roll only (marked so, and never published to GitHub). `None` where this source
    /// can't.
    async fn work_item(&self, _change: &str, _title: &str, _body: &str, _labels: &[&str], _outside: bool) -> anyhow::Result<Option<(u64, String)>> {
        Ok(None)
    }
    /// What closed work item `number` of the change's repo, when someone who speaks for the team
    /// did (roll code's `Code::work_closed_by_team`: done or closed in roll, or its GitHub issue
    /// closed by someone who can push): a note made that item is resolved by it. `None` while
    /// it's open, for anyone else's close, and where this source can't tell.
    async fn work_closed(&self, _change: &str, _number: u64) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// [`Source::work_closed`] for many notes' items at once (`(change, number)`, answered in
    /// that order): one batched read where the source has one (roll code's
    /// `Code::works_closed_by_team`). Otherwise one by one, as here; an item that can't be read
    /// counts as open.
    async fn works_closed(&self, items: &[(String, u64)]) -> anyhow::Result<Vec<Option<String>>> {
        let mut closed = Vec::new();
        for (change, number) in items {
            closed.push(match self.work_closed(change, *number).await {
                Ok(what) => what,
                Err(e) => {
                    tracing::warn!(%change, number, error = %e, "previews: reading a note's work item");
                    None
                }
            });
        }
        Ok(closed)
    }
    /// The work items the source said changed since this was last asked (roll code's `work`
    /// events): only their notes are looked at until the next sweep.
    fn work_changed(&self) -> WorkChanged {
        WorkChanged::default()
    }
    /// The notes whose own issue in the team's tracker (Jira: kept by the tracker's id when the
    /// note was sent there) the tracker said is done, that this hasn't been told of yet
    /// ([`Source::tracked_told`]): roll code's `Code::notes_closed_by_tracker`, set only by the
    /// tracker's signed delivery.
    async fn tracked_closed(&self) -> anyhow::Result<Vec<TrackedClosed>> {
        Ok(Vec::new())
    }
    /// That note is resolved (or gone): [`Source::tracked_closed`] stops answering it.
    async fn tracked_told(&self, _id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// A comment on the change said by roll itself (no person): a note resolved by its fix.
    async fn say(&self, _change: &str, _body: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// The GitHub repository `repo` mirrors through a connected link, if it does: whose Actions'
    /// OIDC tokens a `bypass_issuers` rule with no subject lets into its previews.
    async fn github_repo(&self, _repo: &str) -> anyhow::Result<Option<GithubRepo>> {
        Ok(None)
    }
    /// The git commit of a changeset.
    async fn git_commit(&self, _repo: &str, _revision: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Tell the change (and its pull request) where its preview is. Called after every state
    /// change; must be cheap to repeat.
    async fn report(&self, preview: &Preview, settings: &crate::Settings);
    /// The preview is gone; `teardown`: what the project's teardown said when it failed.
    async fn forget(&self, preview: &Preview, teardown: Option<&str>);
    /// Project `project`'s rules that keep a change from landing (`required`,
    /// [`Settings::required_rules`]; none: nothing does, as with previews off or the project
    /// gone) on the repos it stands for (`repos`; any other repo it held is let go): they hold
    /// every change of them from its first head, whether it has a preview or not, so taking the
    /// preview away never switches them off. Each project tells only its own; a change is held
    /// by every project's. Cheap to repeat.
    ///
    /// [`Settings::required_rules`]: crate::Settings::required_rules
    async fn hold(&self, _project: &str, _repos: &[String], _rules: &[String]) -> anyhow::Result<()> {
        Ok(())
    }
    /// Project `project`'s own filters (`skip_authors`, `paths`, `ignore_paths`) leave change
    /// `change` out at a head (`left`: the head and why), or (`None`) they don't: no preview of it
    /// is coming, so the project's `required` rules don't hold it at that head. Never for what
    /// its author chose (`[skip preview]`, the `no-preview` label, its branch). Cheap to repeat.
    async fn left_out(&self, _project: &str, _change: &str, _left: Option<(&str, &str)>) -> anyhow::Result<()> {
        Ok(())
    }
    /// The projects whose rules [`Source::hold`] holds some repo's changes by: the sweep lets go
    /// of those whose previews are off or whose project went, whichever node told them.
    async fn held_projects(&self) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// What a Git URL service's preview (no roll code change) says on its repository: the
    /// `roll/preview` status and the pull request's comment, as a roll code change's preview
    /// says them (`None`: nothing, e.g. a preview being deleted's status). `deleted`: its last
    /// comment.
    fn git_report_body(&self, _preview: &Preview, _settings: &crate::Settings, _deleted: Option<Option<&str>>) -> Option<GitReportBody> {
        None
    }
    /// The project's previews passed `alert.percent` of their monthly budget: tell the people
    /// who follow its repos (roll code: each repo's `budget` event). `Err` when it couldn't be
    /// queued: the engine tries again on its next pass.
    async fn budget(&self, _repos: &[String], _alert: &BudgetAlert) -> anyhow::Result<()> {
        Ok(())
    }
    /// Columns of the project's parents that previews masked by default and the project hadn't
    /// been told of (roll code: each repo's `masking` event). `Err` when it couldn't be queued:
    /// the engine tries again on its next pass.
    async fn masking(&self, _repos: &[String], _notice: &MaskingNotice) -> anyhow::Result<()> {
        Ok(())
    }
    /// A receiver that fires when roll code changed something (a nudge to pass sooner); what
    /// changed is [`Source::repos_changed`]'s to say.
    fn nudges(&self) -> Option<tokio::sync::broadcast::Receiver<()>>;
    /// The repos the source said changed since this was last asked (roll code's `change` and
    /// `push` events, and its landings): only their projects are discovered until the next sweep.
    /// A source that can't say which answers `missed`, and every project is.
    fn repos_changed(&self) -> ReposChanged {
        ReposChanged { missed: true, ..Default::default() }
    }
}

/// The repos a [`Source`] said changed ([`Source::repos_changed`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReposChanged {
    /// Their names (`owner/name`).
    pub repos: Vec<String>,
    /// The names they were renamed away from that still lead to them (`owner/name`, matched
    /// without case): a canvas keeps the name a repo was put on it by.
    pub old_names: Vec<String>,
    /// Some may have gone unheard (the feed lagged, or a repo couldn't be read): every project is
    /// discovered.
    pub missed: bool,
    /// The branches pushed meanwhile, and by whom: a new note on a branch's or main's preview
    /// tells its last pusher ([`crate::store::Store::branch_pusher`]).
    pub pushes: Vec<BranchPush>,
}

/// A push to a branch roll code took ([`ReposChanged::pushes`]): its repo (`owner/name`), the
/// branch, and who pushed it (roll code's handle for them, never a provider's login).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchPush {
    pub repo: String,
    pub branch: String,
    pub pusher: String,
}

/// The work items a [`Source`] said changed ([`Source::work_changed`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkChanged {
    /// Their numbers, in whichever repo: a note of another repo's item with the same number is
    /// read too, and stays as it is.
    pub numbers: Vec<u64>,
    /// Some may have gone unheard (the feed lagged, or an event named no item): every note's
    /// item is read.
    pub missed: bool,
    /// A tracker said a note's issue is done on this node: [`Source::tracked_closed`] is read.
    pub tracked: bool,
}

/// A note whose tracker issue the tracker said is done ([`Source::tracked_closed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedClosed {
    /// What [`Source::tracked_told`] takes.
    pub id: String,
    pub change: String,
    /// The note's review.
    pub note: String,
    /// "Jira issue PROJ-7".
    pub what: String,
}

/// What a service should run. (No `Debug`: `vars` holds the branches' passwords.)
/// A browser check's result on the service's live deployment, where its backend runs them on
/// previews (roll apps: production's browser checks, once on each head).
#[derive(Clone, Debug, PartialEq)]
pub struct BrowserCheckResult {
    pub name: String,
    /// `None`: not run on the live deployment yet.
    pub passed: Option<bool>,
    pub error: Option<String>,
    /// Where its backend keeps the failure's screenshot and trace, when it kept them.
    pub files: Option<crate::BrowserCheckFiles>,
}

/// The build a service runs now, where its backend keeps each build at a URL of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveBuild {
    /// Its deployment (roll apps' `dep_…`).
    pub id: String,
    /// Its git commit.
    pub revision: String,
    pub url: String,
}

#[derive(Clone)]
pub struct Target {
    pub project: String,
    pub preview: String,
    pub service: String,
    pub host: String,
    pub repo: String,
    /// The changeset (empty for a service from an image).
    pub revision: String,
    /// The git commit of `revision`, for backends that build from git.
    pub git: Option<String>,
    pub spec: ServiceSpec,
    pub sleep_after: Duration,
    /// The preview's environment name in roll apps and roll secrets (`pv-<id>`).
    pub environment: String,
    /// The branches' URLs and the project's overrides, for backends that take variables at
    /// deploy time ([`crate::runtime::Runtime`] reads them fresh when it starts instead).
    pub vars: Vec<(String, String)>,
    /// Each branched resource (kind, parent) with its own variables, unprefixed: a backend
    /// whose services link resources under a prefix (`ORDERS_DATABASE_URL`) points each link
    /// to a branched parent at the branch.
    pub branches: Vec<BranchVars>,
    /// The preview's access token when its project's previews are private (`access: "link"`):
    /// a backend that serves the service itself (roll apps) checks it like the runtime does.
    pub access_token: Option<String>,
    /// The project's previews let in people signed in to roll who may open it (`access:
    /// "team"`): a backend that serves the service itself (roll apps) gates it on signing in.
    pub signed_in: bool,
    /// With `access_token` or `signed_in`: the project's bypass secret's SHA-256 (hex), which
    /// opens it for automation too (`x-roll-preview-bypass`).
    pub bypass_sha256: Option<String>,
    /// With `access_token` or `signed_in`, on a trusted preview: the project's `bypass_issuers`,
    /// each subject resolved for this preview (GitHub's default: its repo's mirror; a rule that
    /// resolves to none left out). A backend whose own gate serves it (roll apps) lets CI's token
    /// in by them (`x-roll-preview-oidc`), as the runtime's gate does.
    pub bypass_issuers: Vec<crate::settings::BypassIssuer>,
    /// The SHA-256 (hex) of the key its preview's services call each other with
    /// (`ROLL_PREVIEW_KEY`, sent in `x-roll-preview-key`; [`crate::store::Store::service_key`]): a
    /// backend whose own gate serves it (roll apps) lets a request carrying it in, as the
    /// runtime's gate does. None: the preview has none (a fork's under `egress_forks: "roll"`),
    /// and the backend drops any it holds.
    pub key_sha256: Option<String>,
    /// Its code is from outside the repo (the preview's `trusted` is false).
    pub untrusted: bool,
    /// Its webhook URLs' paths and their tokens' SHA-256 (hex): a backend whose own gate serves
    /// it (roll apps) lets a request to exactly that path in with the token (`?roll_hook=`).
    pub webhooks: Vec<(String, String)>,
    /// The feedback button on its pages (the project's `feedback`, a change's preview, link
    /// access): a backend that serves the pages itself (roll apps) adds it as the runtime does.
    pub feedback: bool,
    /// What the service's code may reach (the project's `egress`): with `roll`, the runtime runs
    /// it on the preview's own network with no route out.
    pub egress: crate::settings::EgressRule,
    /// With `egress` `roll`: the hosts outside roll it may still reach, through the preview's
    /// egress proxy.
    pub egress_hosts: Vec<String>,
    /// The project's `crons`: a backend's scheduled work (roll apps' crons, scheduled commands and
    /// calls) runs in the preview too; off, it's deployed with its schedule off.
    pub crons: bool,
    /// With `egress` `roll`, for a backend that resolves the environment's secrets itself (roll
    /// apps' `closed_by`): who its keys bound to hosts are used as, the person who last saved
    /// the project's preview rules, or their token. None: nobody (the operator saved them), and
    /// those keys are withheld. The runtime reads it itself ([`crate::Engine`]'s secrets).
    pub maker: Option<String>,
    /// The `n`th rebuild a deploy hook asked for: built again at the same head with nothing
    /// cached (a static site reads its content at build time). roll apps builds with `no_cache`;
    /// the runtime builds at each start anyway.
    pub rebuild: Option<i64>,
    /// The project's `traces`: a backend that keeps traces itself (roll apps) turns its own on
    /// for the preview's environment.
    pub traces: bool,
}

impl Target {
    /// What a backend whose own gate serves the service (roll apps' `pv-` environment's
    /// `access`) is sent: None for a public preview. The link's token, or signing in through
    /// roll (team access); with either, the bypass secret's hash, the preview key's (`null`
    /// drops one the backend holds), whether the code is a fork's, and the webhook URLs. Hashes
    /// only: never the bypass secret, a webhook's token or the key.
    pub fn apps_access(&self) -> Option<serde_json::Value> {
        use serde_json::json;
        let mut a = match (&self.access_token, self.signed_in) {
            (Some(token), _) => json!({ "token": token }),
            (None, true) => json!({ "signed_in": true }),
            (None, false) => return None,
        };
        if let Some(hash) = &self.bypass_sha256 {
            a["bypass_sha256"] = json!(hash);
        }
        a["key_sha256"] = json!(self.key_sha256);
        a["untrusted"] = json!(self.untrusted);
        // Always sent (none clears what the backend holds).
        a["bypass_issuers"] = json!(self.bypass_issuers);
        // Its webhook URLs (roll apps' gate: that path only, `?roll_hook=`, no cookie).
        if !self.webhooks.is_empty() {
            a["webhooks"] = json!(self.webhooks.iter().map(|(path, hash)| json!({ "path": path, "token_sha256": hash })).collect::<Vec<_>>());
        }
        Some(a)
    }
}

/// A deploy the backend accepted that hasn't finished (a build, a rollout): the converge leaves
/// the service deploying and comes back soon, asking again (the deploy call is idempotent).
#[derive(Debug)]
pub struct StillDeploying(pub String);

impl std::fmt::Display for StillDeploying {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "still deploying: {}", self.0)
    }
}

impl std::error::Error for StillDeploying {}

/// Where a view ([`Apps::view`]) is: roll apps' `View.status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewStatus {
    Starting,
    /// Up, with the environment's link variables it reaches none of (`unreached`: roll apps relays
    /// only the links the view's values override, so a call through any other fails there).
    Ready(Vec<String>),
    /// Why (its deploy's error, or what ended it).
    Failed(String),
}

/// A view ([`Apps::view`]) of that name roll apps already has of another deployment (its 409
/// `name_taken`; its other refusals are plain errors, and the run goes on own data): a
/// deploy moved the environment on since the view was asked for. The run is tried again later,
/// never on the preview's own data.
#[derive(Debug)]
pub struct ViewTaken(pub String);

impl std::fmt::Display for ViewTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "roll apps has its view {} of another deployment", self.0)
    }
}

impl std::error::Error for ViewTaken {}

/// A screenshot in a view (`ShotOptions::view`) that the service's holder can't take: it predates
/// views (its hop answered 404), so it would never join the view's instance.
#[derive(Debug)]
pub struct NoView(pub String);

impl std::fmt::Display for NoView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}, which predates roll apps' views", self.0)
    }
}

impl std::error::Error for NoView {}

/// A branched resource's kind and parent, and its own variables (unprefixed).
pub type BranchVars = (Kind, String, Vec<(String, String)>);

/// A project's previews passed a share of `max_usd_month` (docs/previews.md, "Cost").
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BudgetAlert {
    pub project: String,
    pub project_name: String,
    /// 80, then 100.
    pub percent: u32,
    pub spent_usd_month: f64,
    pub max_usd_month: f64,
    /// What the project does at 100% (`budget_action`): `sleep` puts its previews to sleep.
    pub action: crate::settings::BudgetAction,
    /// Set when this says a spent budget holds the project's previews asleep no longer: the
    /// budget was `raised` (or removed), the rule is `notify` again, or a new `month` began.
    /// `percent` is then the share spent now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifted: Option<String>,
}

/// The columns of a project's parents masked by default that it's told of: each once, when a
/// preview's branch was first masked with it (production gained it, or masking by default began).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct MaskingNotice {
    pub project: String,
    pub project_name: String,
    /// How many of each resource's (`kind:parent`), never their names: a repo's event stream is
    /// read by people who may not read the resource's schema. The dashboard names them.
    pub resources: Vec<MaskedCount>,
    /// The columns told of (kept so they're told once), not sent.
    #[serde(skip)]
    pub columns: Vec<crate::MaskedByDefault>,
}

/// A resource's columns masked by default that the project is told of, counted.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct MaskedCount {
    pub resource: String,
    pub columns: usize,
}

/// What's at a path in a service, as a tar, as it's read.
pub type FileStream = Box<dyn tokio::io::AsyncRead + Send + Unpin>;

/// Who asks, as rolld's gate put it on the request: roll secrets decides from it.
pub struct Asker<'a> {
    pub operator: bool,
    pub user: Option<&'a roll_auth::SignedIn>,
    pub grant: Option<&'a roll_auth::Grant>,
    /// The request came through roll's MCP server ([`roll_auth::mcp::through_mcp_server`]): roll
    /// secrets never lets it use a person's approval.
    pub mcp: bool,
}

impl Asker<'_> {
    pub fn of(ext: &axum::http::Extensions) -> Asker<'_> {
        Asker { operator: roll_auth::Operator::on(ext), user: ext.get::<roll_auth::SignedIn>(), grant: roll_auth::Grant::on(ext), mcp: roll_auth::mcp::through_mcp_server(ext) }
    }

    /// Who they are in what's kept: a token by its id, a person by theirs, else the operator.
    pub fn principal(&self) -> String {
        match (self.grant, self.user) {
            (Some(g), _) => format!("token:{}", g.id),
            (None, Some(u)) => u.user.clone(),
            (None, None) => "operator".into(),
        }
    }
}

/// One way the project's rules let its trusted previews read an environment of roll secrets while
/// `secrets.allow_production` is on ([`crate::settings::trusted_reads`]): the base they follow
/// (`rule` `secrets.base`, folder `/`, every key) or one rule's reference (`rule` its scope and
/// name). Where the environment asks for approved reveals, it's lasting access in roll secrets
/// (`registration: "preview"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reads {
    pub rule: String,
    pub env: String,
    pub folder: String,
    pub key: Option<String>,
}

/// roll secrets' refusal that a person can act on (docs/secrets.md, "Approved reveals",
/// "Step-up"): its `code` (`lasting_approval_required`, `reveal_approval_required`,
/// `step_up_required`) and, for a lasting one, the registration to ask with and its project
/// (`lasting`, `project`), kept in previews' answer. Names and places only, never a value.
#[derive(Debug, Clone)]
pub struct Approval {
    pub code: &'static str,
    pub why: String,
    /// The refusal's own fields beside `error` and `code` (a lasting one's `lasting` and `project`).
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// Whether someone may reveal a folder of a project's environment in roll secrets (rolld: roll
/// secrets' own check, `Caller::allows(Reveal, …)`).
pub trait Reveal: Send + Sync {
    fn may_reveal(&self, who: &Asker<'_>, project: &str, env: &str, folder: &str) -> bool;
    /// A reference's environment and folder as roll secrets reads it, or why it can't be one.
    fn place(&self, reference: &str) -> std::result::Result<(String, String), String>;
    /// Whether a rule's reference still reads for a preview in `project` as `maker`, its
    /// writer (`operator`, `usr_…` or `token:…`), may now (roll secrets' `digest_as`: they can
    /// still sign in and reach the project, may still reveal the folder, the key isn't sensitive,
    /// and an `untrusted` preview reaches no protected environment). Asked at every converge,
    /// never cached; it may read a database (called off the async workers). Why not, if not.
    /// `resource`: what the preview stands as on the project's canvas ([`crate::canvas_resource`]).
    fn still(&self, project: &str, resource: (roll_workspace::Kind, &str), untrusted: bool, reference: &str, maker: &str) -> std::result::Result<(), String>;
    /// A reference's value for a preview in `project`, read as `maker`, its writer, may now (roll
    /// secrets' `resolve_as`: what [`Reveal::still`] checks and the read in one, audited there as
    /// the preview's, naming them). For what roll itself sends (a replay's sign-in), never a
    /// variable of a service's: those are roll secrets' own references in the preview's
    /// environment. It may read a database (called off the async workers). Why not, if not: never
    /// a value.
    fn read(&self, project: &str, resource: (roll_workspace::Kind, &str), untrusted: bool, reference: &str, maker: &str) -> std::result::Result<String, String>;
    /// `who` saving the project's rules (roll secrets' `keep_preview_reads`): each of `asked`
    /// (read by trusted previews now and not before) needs their reveal there and, where the
    /// environment asks for approved reveals, a lasting approval for exactly it, used and
    /// recorded in roll secrets now; refused, nothing is used ([`crate::Error::ApprovalRequired`]
    /// for what they can ask for). Each of `kept` is asked nothing, but uses an approval that's
    /// waiting for it; those still without one come back as lasting definitions to ask with. What
    /// the project's other rules recorded is dropped. It writes roll secrets' database (called off
    /// the async workers), before previews saves the rules.
    fn keep_lasting(&self, who: &Asker<'_>, project: &str, asked: &[Reads], kept: &[Reads]) -> crate::Result<Vec<serde_json::Value>>;
    /// Why each of `reads` (the project's rules as saved) may not be read by a trusted preview now:
    /// its environment asks for approved reveals and no lasting approval for that rule is
    /// recorded, or whoever it was approved for may no longer reveal there. Asked at every start
    /// and wake, never cached; it reads a database (called off the async workers).
    fn unheld(&self, project: &str, reads: &[Reads]) -> std::result::Result<Vec<String>, String>;
    /// Whether `env` of `project` asks for approved reveals: a preview's own variable never names
    /// its keys (only the project's rules hold a lasting approval). It reads a database.
    fn asks_approval(&self, project: &str, env: &str) -> std::result::Result<bool, String>;
}

/// A preview's interception (docs/previews.md, "Keys a preview never holds"): the hosts its
/// placeholders' keys are bound to, the CA its containers trust for them, and what serves them.
pub struct Intercepted {
    /// The CA's record: a new one (its bound hosts changed) restarts the preview's services, which
    /// trust its certificate.
    pub id: String,
    pub hosts: Vec<String>,
    pub ca_pem: String,
    pub interception: std::sync::Arc<dyn crate::intercept::Interception>,
}

/// Whether a preview holds placeholders to swap (rolld: roll secrets' interception CA for its
/// consumer). `None`: nothing to intercept, and its egress is as it was. May block.
pub trait Intercepts: Send + Sync {
    fn of(&self, preview: &str) -> anyhow::Result<Option<Intercepted>>;
    /// The preview is gone: its placeholders and CAs end at once (roll secrets' `end_consumer`).
    fn end(&self, _preview: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

/// The consumer roll secrets issues a preview's placeholders and interception CA for.
pub fn intercept_consumer(preview: &str) -> String {
    format!("preview:{}", crate::engine::env_name(preview))
}

/// Seals a preview's own variables at rest (rolld: AES-256-GCM under `ROLL_SECRET_KEY`), each
/// bound to its `aad` (the preview's id), so a value copied to another row doesn't open.
pub trait Sealer: Send + Sync {
    fn seal(&self, aad: &str, plain: &str) -> String;
    /// `None`: not one this key sealed for `aad`.
    fn open(&self, aad: &str, sealed: &str) -> Option<String>;
    /// Bytes (a replay's picture or font) sealed as [`Sealer::seal`] seals text: rolld's seals
    /// them as they are, so they aren't base64 twice over.
    fn seal_bytes(&self, aad: &str, plain: &[u8]) -> String {
        use base64::Engine as _;
        self.seal(aad, &base64::engine::general_purpose::STANDARD.encode(plain))
    }
    fn open_bytes(&self, aad: &str, sealed: &str) -> Option<Vec<u8>> {
        use base64::Engine as _;
        self.open(aad, sealed).and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
    }
    /// How a rotation's reseal moves what this seals onto the current key (rolld's: the
    /// deployment key's ring). `None`: one key only, nothing to move.
    fn resealer(&self) -> Option<&dyn roll_keyring::Resealer<Which = ()>> {
        None
    }
}

/// What shrinks a replay's photos past [`crate::recording::assets::PICTURE_MAX`] outside rolld's
/// process (docs/previews.md, "Its pictures and fonts, from roll"): rolld's runtime, in roll's
/// browsers image with no network. Each picture's WebP, or why it wasn't made, in the order asked;
/// what comes back is the page's picture, checked again ([`crate::recording::assets::shrunk_ok`]).
#[async_trait]
pub trait Shrinker: Send + Sync {
    async fn shrink(&self, pictures: Vec<crate::recording::assets::Shrink>) -> anyhow::Result<Vec<Result<Vec<u8>, String>>>;
}

/// What reads an OpenTelemetry export request (OTLP/HTTP: protobuf or JSON, gzip or not) into
/// spans (rolld: roll apps' reader). An error is the request's fault.
pub trait SpanReader: Send + Sync {
    fn spans(&self, body: &[u8], json: bool, gzip: bool) -> anyhow::Result<Vec<crate::engine::traces::Span>>;
}

/// A terminal's stream, both ways (a hijacked Docker exec).
/// A laptop's process standing in for a service (`roll preview swap`): the HTTP/2 connection its
/// tunnel carries, which the laptop serves.
pub type Laptop = hyper::client::conn::http2::SendRequest<axum::body::Body>;

/// A page of a preview's service as roll read it (`GET …/fetch`): its status, the headers worth
/// seeing, and its body up to [`FETCH_MAX`] bytes (or what its reader asked for).
pub struct Fetched {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
}

/// The session a replay's sign-in made on one side's run (`replay_login`): what that run's
/// replayed requests carry. Held only while the replay runs: never stored, logged or shown, and
/// never on the replay's record (its `Debug` says only what it holds).
#[derive(Clone, Default, PartialEq)]
pub struct Session {
    /// A `Cookie` header's value (`a=1; b=2`).
    pub cookie: Option<String>,
    /// An `Authorization` header's value.
    pub authorization: Option<String>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("cookie", &self.cookie.is_some()).field("authorization", &self.authorization.is_some()).finish()
    }
}

/// A request replayed on a copy of a preview's data ([`Apps::send`]): a GET, or a kept write,
/// with the session its run's sign-in made when the replay signed in there.
pub struct Ask<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub content_type: Option<&'a str>,
    pub body: Vec<u8>,
    pub session: Option<&'a Session>,
}

/// A replay's sign-in as the service answered it ([`Apps::sign_in`]): its status, and what a
/// session is made of. Credentials, as a [`Session`] is.
pub struct SignInAnswer {
    pub status: u16,
    /// Its `Set-Cookie` headers, at most [`SIGN_IN_COOKIES`], each up to [`SIGN_IN_HEADER_MAX`].
    pub set_cookies: Vec<String>,
    /// Its `Authorization` header, when the app answers one (devise-jwt's way).
    pub authorization: Option<String>,
    /// Its body, read as [`Fetched`]'s is (a token in a JSON answer).
    pub body: Vec<u8>,
}

impl std::fmt::Debug for SignInAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignInAnswer").field("status", &self.status).field("set_cookies", &self.set_cookies.len()).field("authorization", &self.authorization.is_some()).finish_non_exhaustive()
    }
}

/// The most cookies a replay's sign-in keeps, and the longest header it reads.
pub const SIGN_IN_COOKIES: usize = 20;
pub const SIGN_IN_HEADER_MAX: usize = 4 << 10;

/// The most of a page `GET …/fetch` reads.
pub const FETCH_MAX: usize = 256 << 10;

/// roll's OIDC issuer for a preview's own services (roll secrets', in process: Vercel's OIDC
/// federation): a token whose `sub` is `roll-previews:<project>:<preview>:<service>`, for `aud`, at
/// most an hour. roll secrets refuses a fork's preview itself; rolld's checks the project stands
/// for the service's repo. `None` where the issuer isn't on this server (no public URL).
#[async_trait]
pub trait Issuer: Send + Sync {
    async fn issue(&self, project: &str, repo: &str, preview: &str, service: &str, aud: &str, ttl: std::time::Duration) -> anyhow::Result<Option<String>>;
}

/// An agent's run on a service's page (`POST …/try`), as the browser saw it: its picture, the
/// page's status, the step that found nothing, its visible text and what went wrong on the way.
/// Serialised (its PNG as base64) when it's taken on the node a roll apps instance runs on.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Tried {
    #[serde(with = "png_b64::opt")]
    pub png: Option<Vec<u8>>,
    pub status: u16,
    pub step_failed: Option<String>,
    pub text: String,
    pub errors: Vec<String>,
    /// What its sign-in said (`checks.login`), when it signed in first.
    #[serde(default)]
    pub login: Option<String>,
}

pub trait ShellIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> ShellIo for T {}

/// A terminal in a running service: what [`Apps::resize_shell`] takes, and its stream.
pub struct Shell {
    pub id: String,
    pub io: Box<dyn ShellIo>,
}

impl Shell {
    /// A Docker exec's hijacked connection as a terminal.
    pub fn upgraded(id: String, io: hyper::upgrade::Upgraded) -> Shell {
        Shell { id, io: Box::new(hyper_util::rt::TokioIo::new(io)) }
    }
}

/// What a backend can keep of a project's rules where it runs the project's code ([`Apps::can`];
/// docs/previews.md, "What a runtime can keep"). A rule that asks for more is refused when it's
/// saved, and one saved earlier when a preview would start ([`crate::Settings::unkept`],
/// [`crate::Settings::unkept_at_start`]): never ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Can {
    /// What runs the project's code here, as a refusal names it (`docker`, `fargate`).
    pub runtime: String,
    /// `egress: "roll"` for its services: their code on a network with no route out.
    pub closed_egress: bool,
    /// The same for a command roll runs for it (`seed`, `release`, `teardown`): always roll's
    /// own runtime, whatever runs its services.
    pub closed_jobs: bool,
    /// roll's browser for a running service: screenshots (and so a visual review), the pages'
    /// checks and the notes' crops.
    pub browser: bool,
    /// That browser inside the service's own network (roll's runtime on this host), so also
    /// what a visitor's way in doesn't give: the project's flows (replayed on a copy that's shut
    /// in), an agent's `try` (answered within its minute), the other browsers' runs and
    /// Storybook's stories. False where the browser is a task of its own
    /// ([`code_preview::Browser::Apart`]: docs/previews.md, "Checks on the fleet").
    pub browser_beside: bool,
    /// A closed network still reaches the preview's branches of roll's products over their own
    /// protocols (Postgres, Redis, Kafka, CQL, AMQP), as Docker's does. False for a closed task
    /// on the fleet, whose one way out is the nodes' proxy: HTTPS to hosts its project lists
    /// (docs/previews.md, "Roll-only egress on the fleet").
    pub closed_products: bool,
}

impl Can {
    /// What roll's own runtime keeps, on isolation `runtime`.
    pub fn of(runtime: &str, can: code_preview::Can) -> Can {
        let closed_products = can.closed_egress && runtime != "fargate";
        Can { runtime: runtime.to_string(), closed_egress: can.closed_egress, closed_jobs: can.closed_egress, browser: can.browser.any(), browser_beside: can.browser == code_preview::Browser::Beside, closed_products }
    }
}

/// A seed run: the project's command, on the preview's tree, with its variables. (No `Debug`:
/// `env` holds passwords.)
#[derive(Clone)]
pub struct SeedJob {
    pub preview: String,
    pub repo: String,
    pub revision: String,
    pub seed: crate::settings::Seed,
    pub env: Vec<(String, String)>,
    /// What its code may reach, as the preview's services (`Settings::egress_for`): a fork's
    /// migrations run with its branched data, so they're held to it too.
    pub egress: crate::settings::EgressRule,
    pub egress_hosts: Vec<String>,
    /// Takes its whole output as it comes (followed live and kept, `…/logs?job=`), where the
    /// backend can give it; `seed`'s answer is only the output's tail.
    pub watch: Option<code_preview::docker::Watch>,
}

/// A service in a project's catalog (roll apps): a repo's (built at a revision) or an image's.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogService {
    pub name: String,
    /// `owner/name` for a repo source.
    pub repo: Option<String>,
    /// Where in the repo it builds from (`apps/web`; empty: the repo's root).
    pub root: String,
    pub memory_mb: u32,
}

/// Builds a service's environment when it starts (the runtime starts lazily, on a request).
#[async_trait]
pub trait EnvSource: Send + Sync {
    /// The target `service` of `preview` runs now, and its environment.
    async fn env(&self, preview: &str, service: &str) -> anyhow::Result<(Target, Vec<(String, String)>)>;
    /// A request reached the preview: it's in use.
    fn touched(&self, preview: &str);
}

/// A line a preview's service wrote, masked, for a log drain: when (ms), whether on stderr, what.
#[derive(Clone, Debug, PartialEq)]
pub struct DrainLine {
    pub t: i64,
    pub stderr: bool,
    pub text: String,
}

/// Which of a drain's sources a preview's lines are: a running service's output, or a job's
/// (`release`, `seed`, `teardown`: roll apps' `build`, where deploy-time commands go).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DrainSource {
    Runtime,
    Build,
}

impl DrainSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DrainSource::Runtime => "runtime",
            DrainSource::Build => "build",
        }
    }
}

/// A project's log drains (roll apps' `…/projects/{project}/drains`): the ones that take
/// previews' runtime output get a preview's services on roll's runtime too, in its `pv-`
/// environment, as roll apps' own preview environments' output.
#[async_trait]
pub trait Drains: Send + Sync {
    /// Whether any of the project's drains takes previews' lines of `source` (cheap: asked each
    /// pass).
    async fn wanted(&self, project: &str, source: DrainSource) -> bool;
    /// A service's (or a job's) lines, masked, oldest first. Never waits (a drain that can't keep
    /// up loses lines).
    fn send(&self, project: &str, environment: &str, service: &str, source: DrainSource, lines: Vec<DrainLine>);
}

/// Where services run: roll apps once it lands, [`crate::runtime::Runtime`] until then.
#[async_trait]
pub trait Apps: Send + Sync {
    /// The project's services, when this backend keeps a catalog (roll apps). `None`: the
    /// services are the project's repos' `roll.toml` `[preview]`.
    async fn catalog(&self, _project: &str) -> anyhow::Result<Option<Vec<CatalogService>>> {
        Ok(None)
    }

    /// From now on the service runs `t` (it may start on the first request). Whatever runs an
    /// older revision stops. Returns the service's URL when the backend chooses it.
    async fn deploy(&self, t: &Target) -> anyhow::Result<Option<String>>;
    /// Start it now, if it isn't running.
    async fn wake(&self, preview: &str, service: &str) -> anyhow::Result<()>;
    /// Stop it now; the next request starts it again.
    async fn sleep(&self, preview: &str, service: &str);
    /// Stop it for good. Ok when it's already gone; an error is retried (the preview keeps the
    /// service until it succeeds, so nothing is left running).
    async fn remove(&self, preview: &str, service: &str) -> anyhow::Result<()>;
    async fn logs(&self, preview: &str, service: &str, lines: usize) -> Vec<String>;
    /// The latest requests to the preview's services through roll, newest first (none where the
    /// backend serves them itself).
    fn requests(&self, _preview: &str) -> Vec<crate::RequestLine> {
        Vec::new()
    }
    /// What the service's environment cost this month where something else runs and bills it
    /// (roll apps: its `pv-` environment's builds, compute and egress at roll apps' prices), or
    /// `None` when roll's runtime runs it and its time is counted here.
    async fn spent_usd(&self, _preview: &str, _service: &str) -> Option<f64> {
        None
    }
    /// Keep a service down where its backend wakes it by itself (roll apps wakes its own on a
    /// visit: its `pv-` environment paused), `true` while the preview is over its size cap and
    /// `false` once it isn't. roll's runtime refuses a capped preview's start itself.
    async fn hold_down(&self, _preview: &str, _service: &str, _down: bool) -> anyhow::Result<()> {
        Ok(())
    }
    /// What the service uses right now, `(cores, resident bytes)`: `None` when it isn't running
    /// (or the backend can't tell).
    async fn metrics(&self, _preview: &str, _service: &str) -> Option<(f64, u64)> {
        None
    }
    /// The build the service runs now, `(its git commit, its own URL)`, where the backend keeps
    /// each build reachable at a URL of its own (roll apps' deployment URLs): kept as an earlier
    /// push when a new head replaces it. None where it doesn't (the runtime keeps its own).
    async fn live_build(&self, _preview: &str, _service: &str) -> Option<LiveBuild> {
        None
    }
    /// Production's browser checks on the service's live deployment, each with its result once
    /// it has run there; `None` where the backend runs none for it.
    async fn browser_checks(&self, _preview: &str, _service: &str) -> Option<Vec<BrowserCheckResult>> {
        None
    }
    /// A build like `deployment` (an earlier head's), taking no traffic, with `plain` and the
    /// branches' `branches` in place of the environment's own (an earlier push's own copy of the
    /// data): its own URL once it's ready. `None` where the backend can't (it then shares the
    /// preview's data).
    async fn view_build(&self, _preview: &str, _service: &str, _deployment: &str, _plain: &[(String, String)], _branches: &[BranchVars]) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Whether this backend runs views ([`Apps::view`]): roll apps' health says `views`.
    async fn views(&self) -> bool {
        false
    }
    /// The deployment the service's preview environment serves now (roll apps' `active.id`),
    /// which a view is made of ([`Apps::view`]). `Ok(None)`: none here.
    async fn active_deployment(&self, _preview: &str, _service: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// View `name` of the service in the preview's environment (roll apps' `PUT …/views/{name}`):
    /// `deployment` (read once a view, [`Apps::active_deployment`]) again, shut in, taking no
    /// traffic but its own, with `plain` and each link to a branched parent from `branches` (as a
    /// deploy sets them) over the environment's own values for those names. Made, or the one of
    /// that name with the same values: asking again polls it. `Ok(None)`: none here (not this
    /// backend's service, or no views). One of that name of another deployment: [`ViewTaken`].
    async fn view(&self, _preview: &str, _service: &str, _name: &str, _deployment: &str, _plain: &[(String, String)], _branches: &[BranchVars]) -> anyhow::Result<Option<ViewStatus>> {
        Ok(None)
    }
    /// View `name` gone, with its values and instances; Ok when there's none.
    async fn delete_view(&self, _preview: &str, _service: &str, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// Its errors in the last `minutes`, grouped (none where the backend can't tell when a line
    /// was written). Text the backend cuts before grouping it is masked first with `masks`' values
    /// (`crate::mask_cut`), read only when there's an error; the engine masks every title and
    /// sample again. `None`: only the counts are used, nothing is masked and no text leaves.
    async fn errors(&self, _preview: &str, _service: &str, _minutes: i64, _masks: Option<&crate::engine::ErrorMasks<'_>>) -> crate::Result<Vec<crate::ErrorGroup>> {
        Ok(Vec::new())
    }
    /// The service's output as it comes, after its last `lines`: `None` where it can't be
    /// followed (the engine reads `logs` again every few seconds instead).
    async fn follow(&self, _preview: &str, _service: &str, _lines: usize) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        None
    }
    /// The service's output from `since` (a Docker stamp, RFC 3339, or Unix seconds) as it comes,
    /// each line `(stderr, "<RFC 3339 stamp> <text>")`, for the project's log drains. `None`
    /// where this backend doesn't run it (roll apps drains its own instances' output).
    async fn drain_from(&self, _preview: &str, _service: &str, _since: &str) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        None
    }
    /// After a reset of the whole preview's data: empty the data the backend holds for the service
    /// itself, apart from the preview's branches (roll apps' template previews: MySQL, MongoDB,
    /// RabbitMQ), and set its own first-deploy seed (`run.preview_seed`) due again for the next
    /// deploy that goes live. `Ok(Some(what was emptied))`; `Ok(None)` where the backend holds
    /// none for it (roll's runtime) or can't (an older roll apps).
    async fn reset_data(&self, _preview: &str, _service: &str) -> anyhow::Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// Run a project's seed command to its end: `Ok((exit code, the output's tail))`.
    async fn seed(&self, _job: &SeedJob) -> anyhow::Result<(i32, String)> {
        anyhow::bail!("this server can't run seed commands")
    }
    /// The project's own preview domain, verified (roll apps' project preview domain: a wildcard
    /// custom domain, `*.preview.acme.dev`), as `(base, https)`: its previews answer on
    /// `<label>.<base>`. `None`: none, or not verified yet (rolld's preview domain then).
    async fn preview_domain(&self, _project: &str) -> Option<(String, bool)> {
        None
    }

    /// The memory the service's live deployment runs with in this preview (a backend's preview
    /// settings and the environment's own over the service's). `None`: not known, the catalog's.
    async fn memory_mb(&self, _preview: &str, _service: &str) -> Option<u32> {
        None
    }
    /// Ask the service for `path` (starting it if it sleeps): its status and the first line of
    /// what it said. `None`: this backend can't tell (a health check is then skipped).
    async fn probe(&self, _preview: &str, _service: &str, _path: &str) -> anyhow::Result<Option<(u16, String)>> {
        Ok(None)
    }
    async fn screenshot(&self, _preview: &str, _service: &str, _opts: &ShotOptions) -> anyhow::Result<Option<Shot>> {
        Ok(None)
    }
    /// Whether services run by the project's app platform (a `catalog`) can be screenshotted too,
    /// so a project there gets a baseline.
    fn screenshots_apps(&self) -> bool {
        false
    }
    /// What it's doing on this node (`None`: never started here).
    fn status(&self, preview: &str, service: &str) -> Option<ServiceState>;
    /// The services running on this node now, as `(preview, service)`: every one [`Apps::status`]
    /// would say is `Running`, from what the backend itself holds (nothing is read to answer).
    /// The engine's timer pass follows their output from this, without reading the previews. No
    /// default, as `warm`.
    fn running(&self) -> Vec<(String, String)>;
    /// Asleep but frozen, not stopped (the runtime's warm window): its process, and whatever
    /// credentials it holds, come back on the next request. No default: a backend that wraps
    /// another must pass it on (a frozen service's leases were revoked when one didn't).
    fn warm(&self, preview: &str, service: &str) -> bool;
    /// The hosts the preview's egress proxy refused lately (its project's `egress_hosts` don't
    /// list them), each once. No default, as `warm`.
    async fn egress_refused(&self, preview: &str) -> Vec<String>;
    /// What this backend can keep of `project`'s rules ([`Can`]), from what runs the project's
    /// code here: nothing a project's own settings or code can change. An error (what runs it
    /// couldn't be read) is never an answer: a caller then starts nothing closed, and lets go of
    /// no rule that holds a change. No default: a backend says what it enforces.
    async fn can(&self, project: &str) -> anyhow::Result<Can>;
    /// What a backend's own egress proxies swapped and refused for the preview's keys, where the
    /// backend resolves its secrets itself (roll apps' `pv-` environments). None: nothing there.
    /// No default, as `warm`.
    async fn intercepted(&self, preview: &str) -> Option<crate::AppsIntercepted>;
    /// A login shell in the running service (started if it sleeps), `cols` by `rows`. `None`
    /// where this backend has none here: roll apps' services have roll apps' own shell, on
    /// their `pv-` environment.
    async fn shell(&self, _preview: &str, _service: &str, _cols: u16, _rows: u16) -> anyhow::Result<Option<Shell>> {
        Ok(None)
    }
    async fn resize_shell(&self, _id: &str, _cols: u16, _rows: u16) -> anyhow::Result<()> {
        Ok(())
    }
    /// Someone is using the service through a terminal: it doesn't go to sleep meanwhile.
    fn hold(&self, _preview: &str, _service: &str) {}
    /// What's at `path` in the running service (started if it sleeps), as a tar. `None` where
    /// this backend has none here: roll apps' services have roll apps' own `…/files`, on their
    /// `pv-` environment.
    async fn read_files(&self, _preview: &str, _service: &str, _path: &str) -> anyhow::Result<Option<FileStream>> {
        Ok(None)
    }
    /// The service's recent traces where the backend keeps them itself (roll apps' `pv-`
    /// environment's), newest first; none elsewhere (roll's runtime: the engine keeps those).
    async fn traces(&self, _preview: &str, _service: &str, _minutes: i64) -> Vec<crate::engine::traces::TraceRow> {
        Vec::new()
    }
    /// One of those traces' spans, oldest first; `None` where it isn't this backend's.
    async fn trace(&self, _preview: &str, _service: &str, _trace: &str) -> Option<Vec<crate::engine::traces::Span>> {
        None
    }
    /// One TCP connection to `port` inside the running service (started if it sleeps), from its
    /// own network namespace, so any port it listens on is reachable, published or not. `None`
    /// where this backend has none here (roll apps' services: roll apps' own tunnel).
    async fn forward(&self, _preview: &str, _service: &str, _port: u16) -> anyhow::Result<Option<Box<dyn ShellIo>>> {
        Ok(None)
    }
    /// `path` of the service in a browser, `steps` taken on it (a page state's steps), in the
    /// service's network (`…/try`), signed in first with `login` when it's given (a trusted
    /// preview's `checks.login`). `None` where this backend can't.
    async fn try_page(&self, _preview: &str, _service: &str, _path: &str, _steps: &[crate::settings::Step], _login: Option<&crate::ports::Login>) -> anyhow::Result<Option<Tried>> {
        Ok(None)
    }
    /// `path` of the service, read through roll's own way in, `GET` or `HEAD`, its body up to
    /// `most` bytes ([`FETCH_MAX`] for a page): the runtime's own proxy past its gate; a roll
    /// apps service through roll apps' proxy at its `url`, with the preview's link token
    /// (`access`) as a visitor's cookie. `None` where this backend can't.
    #[allow(clippy::too_many_arguments)]
    async fn fetch(&self, _preview: &str, _service: &str, _url: &str, _access: Option<&str>, _path: &str, _head: bool, _most: usize) -> anyhow::Result<Option<Fetched>> {
        Ok(None)
    }
    /// A request sent to the service as [`Self::fetch`] reads it (one replayed on a copy of the
    /// preview's data: a GET, or a kept write), carrying its session when the replay signed in
    /// on that run: its answer, read as `fetch` reads one. `None` where this backend can't (roll
    /// apps' services: roll apps' proxy).
    async fn send(&self, _preview: &str, _service: &str, _ask: Ask<'_>) -> anyhow::Result<Option<Fetched>> {
        Ok(None)
    }
    /// A replay's sign-in (`replay_login`: `method` `path` with a JSON `body`) sent to a replay's
    /// run on a copy (`<name>@replay-…`, never a service as it serves), as [`Self::send`] sends a
    /// write: its answer, with what a session is made of. `None` where this backend can't.
    async fn sign_in(&self, _preview: &str, _service: &str, _method: &str, _path: &str, _body: Vec<u8>) -> anyhow::Result<Option<SignInAnswer>> {
        Ok(None)
    }
    /// Whether `service` can be swapped for a laptop's process here (`roll preview swap`): roll's
    /// runtime serves its requests itself; roll apps' services are roll apps'.
    async fn can_swap(&self, _preview: &str, _service: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// The service's requests go to `to` while it's there, instead of its container; `None` gives
    /// them back.
    fn swap(&self, _preview: &str, _service: &str, _to: Option<Laptop>) {}
    /// A tar's files written under `dir` in the running service (started if it sleeps). `false`
    /// where this backend has none here.
    async fn write_files(&self, _preview: &str, _service: &str, _dir: &str, _tar: &std::path::Path) -> anyhow::Result<bool> {
        Ok(false)
    }
}

/// Who may open a project's previews under `access: "team"` (rolld fills it from roll's
/// accounts and the workspace): asked when a ticket is given and again every few minutes of a
/// session. `session` is the roll session (`ses_…`) that asked for the ticket: once it no longer
/// signs its person in (signed out, revoked, expired), the answer is no. A failed lookup is a
/// no. It may read a database: it's called off the async workers.
pub trait Visitors: Send + Sync {
    fn may_open(&self, user: &str, session: &str, project: &str) -> bool;
    /// Whether `user` (`usr_…`) can write `project`'s previews now (what `POST …/wake` asks of a
    /// person): whose visit wakes a preview asleep for a spent budget. A failed lookup is a no.
    /// It may read a database: called off the async workers.
    fn writes(&self, _user: &str, _project: &str) -> bool {
        false
    }
    /// `project`'s owners and admins (`usr_…`): who is mailed when a spent budget puts its
    /// previews to sleep. It may read a database: called off the async workers.
    fn managers(&self, _project: &str) -> Vec<String> {
        Vec::new()
    }
    /// Whether `user` (`usr_…`), who made a share link, may still open `project`'s previews: the
    /// link works only while they do (an account that still signs in, with a role that reveals a
    /// preview). Unlike [`Visitors::may_open`], no session: the link is theirs, not a visit of
    /// theirs. A failed lookup is an error, never a no: a no ends what they made for good. It may
    /// read a database: called off the async workers.
    fn maker_reaches(&self, _user: &str, _project: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
    /// Every name a person goes by where a change's author is written (their roll handle, and the
    /// login of each GitHub account linked to them): how an author is told apart, whichever name
    /// their change carries. It may read a database: it's called off the async workers. An error
    /// refuses the accept (an author isn't let through because their names couldn't be read).
    fn names_of(&self, _user: &str) -> anyhow::Result<Names> {
        Ok(Names::default())
    }
    /// The account (`usr_…`) roll handle `handle` names, if any: whose own settings a note's mail
    /// reads. Called off the async workers.
    fn account(&self, _handle: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// The account (`usr_…`) that linked the GitHub account with login `login` (a pull request's
    /// `user.login`), if exactly one did: whom a failed preview's mail reaches. Called off the
    /// async workers.
    fn account_of_github(&self, _login: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Project `project`'s name, for a mail's words (its id when it can't be read).
    fn project_name(&self, _project: &str) -> Option<String> {
        None
    }
    /// Mail person `user` (`usr_…`) about `project`'s preview, to their own address, while their
    /// own role in the project opens its previews (the check [`Visitors::mentionable`] makes;
    /// being roll's admin isn't a role in it): `false` when there's nobody to tell (no address, no
    /// longer on the project, mail not set up). `unsubscribe`: their one-click link (RFC 8058),
    /// sent as `List-Unsubscribe`, with `List-Unsubscribe-Post` when it's `https:`. An error is
    /// worth trying again.
    /// Called off the async workers.
    fn mail(&self, _user: &str, _project: &str, _subject: &str, _text: &str, _unsubscribe: Option<&str>) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// Whether account `user`'s (`usr_…`) own role in `project` opens its previews now, as
    /// [`Visitors::mentionable`] asks of a handle: whom a note may be assigned to, and whether an
    /// assignment still counts (docs/previews.md, "Notes assigned, with a priority"). Being roll's
    /// admin isn't a role in the project. A failed lookup is a no. Called off the async workers.
    fn opens(&self, _user: &str, _project: &str) -> bool {
        false
    }
    /// Whether roll handle `handle` names a person whose own role in `project` opens its previews
    /// now: whom a note's `@handle` mentions. Being roll's admin isn't a role in the project, so
    /// a tenant's note never reaches roll's own admins. A handle nobody has and one whose person
    /// isn't on the project get the same no, so a mention never says whether an account exists.
    /// A failed lookup is a no. Called off the async workers.
    fn mentionable(&self, _handle: &str, _project: &str) -> bool {
        false
    }
}

/// A project's secrets, per environment (roll secrets; docs/secrets.md).
#[async_trait]
pub trait Secrets: Send + Sync {
    /// Make environment `env` exist, inheriting `base`, with exactly `vars` as its own values
    /// (one no longer wanted is deleted). `trusted`: it may read a protected base (the project
    /// allows production and the change is trusted). It expires by itself `expires_at` (ms) at the
    /// latest, so a teardown that never happened leaves nothing for long; each converge pushes
    /// that out.
    /// `branches`: what the preview branched (`(kind, parent)`): a link of the environment (or its
    /// base) to one of those parents isn't resolved but comes back in [`Resolved::followed`].
    /// `refs`: the project's rules' `roll://` references (checked when they were saved), kept as
    /// roll secrets' own references; every value in `vars` is plain text, whatever it looks like.
    #[allow(clippy::too_many_arguments)]
    async fn ensure(&self, project: &str, env: &str, base: &str, vars: &[(String, String)], refs: &[(String, String)], trusted: bool, expires_at: i64, branches: &[(Kind, String)]) -> anyhow::Result<()>;
    /// Every variable of `env`, inherited ones included, for `consumer` (a start of one service,
    /// a job): a dynamic link issues it a fresh credential under a lease ([`Resolved::leases`]),
    /// which the caller renews while it runs and revokes when it stops.
    /// `untrusted`: nothing of a protected environment resolves (directly, by reference, by
    /// import or through the base): what the preview's code reads is its own overrides and links.
    /// `dynamic: false`: no dynamic credential is issued at all (those keys are left out), for a
    /// read that starts nothing (masking a preview's logs).
    async fn resolve(&self, project: &str, env: &str, untrusted: bool, dynamic: bool, consumer: &str) -> anyhow::Result<Resolved>;
    /// [`Secrets::resolve`] with every key bound to hosts answered as a placeholder (`rlph_…`) for
    /// `consumer`, made by `maker` (who last saved the project's preview rules): its egress proxy
    /// swaps them (docs/previews.md, "Keys a preview never holds"). When the maker may no longer,
    /// it resolves as without placeholders and says so in `problems`.
    async fn resolve_with_placeholders(&self, project: &str, env: &str, untrusted: bool, dynamic: bool, consumer: &str, maker: &str) -> anyhow::Result<Resolved> {
        let _ = maker;
        self.resolve(project, env, untrusted, dynamic, consumer).await
    }
    /// The links of environment `env` (its own and what it inherits or imports): `(key, kind,
    /// resource, field)`, with no values (nothing resolved, no lease).
    async fn links(&self, _project: &str, _env: &str) -> anyhow::Result<Vec<(String, Kind, String, String)>> {
        Ok(Vec::new())
    }
    /// Push a lease's end out: `Some(its new end, ms)`, or `None` once it has ended (revoked,
    /// expired, past its longest life): a new start resolves a new credential then.
    async fn renew(&self, _project: &str, _lease: &str) -> anyhow::Result<Option<i64>> {
        Ok(None)
    }
    /// End a lease now (Ok when it already has).
    async fn revoke(&self, _project: &str, _lease: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// Delete the environment, revoking every lease it issued.
    async fn delete(&self, project: &str, env: &str) -> anyhow::Result<()>;
}

/// An environment's values, and the keys that didn't resolve (`KEY: why`: a reference to
/// nothing, a protected value an untrusted preview may not read).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    pub values: Vec<(String, String)>,
    pub problems: Vec<String>,
    /// The leases of the dynamic credentials among `values`.
    pub leases: Vec<String>,
    /// Keys of links to a parent the preview branched, which roll secrets resolved nothing for:
    /// `(name, kind, parent, field)`. The engine sets each from the branch ([`crate::names::follow`]).
    pub followed: Vec<(String, Kind, String, String)>,
    /// Keys of `values` linked to a field that isn't a credential (a host, a port, a database's
    /// name): roll secrets' `plain`. A preview's logs show them; every other value is masked.
    pub plain: Vec<String>,
    /// Keys answered as placeholders, with the hosts each is bound to.
    pub placeholders: Vec<(String, Vec<String>)>,
}

/// Until roll secrets lands: no environments, so services get the project's overrides and the
/// branches' URLs only.
pub struct NoSecrets;

#[async_trait]
impl Secrets for NoSecrets {
    async fn ensure(&self, _: &str, _: &str, _: &str, _: &[(String, String)], _: &[(String, String)], _: bool, _: i64, _: &[(Kind, String)]) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resolve(&self, _: &str, _: &str, _: bool, _: bool, _: &str) -> anyhow::Result<Resolved> {
        Ok(Resolved::default())
    }

    async fn delete(&self, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}
