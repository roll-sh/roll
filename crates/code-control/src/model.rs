//! Records as the API returns them (docs/code/http-api.md is the contract).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OwnerKind {
    User,
    Org,
}

impl OwnerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            OwnerKind::User => "user",
            OwnerKind::Org => "org",
        }
    }
    pub fn parse(s: &str) -> OwnerKind {
        if s == "org" { OwnerKind::Org } else { OwnerKind::User }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Owner {
    #[serde(skip)]
    pub id: String,
    pub name: String,
    pub kind: OwnerKind,
    pub display_name: String,
    pub bio: Option<String>,
    pub url: Option<String>,
    pub created_at: i64,
    pub repos_count: u64,
    /// The owner shows its agents' usage on its profile (`GET /owners/{owner}/profile`).
    pub show_usage: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

impl Visibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Visibility::Public => "public",
            Visibility::Private => "private",
        }
    }
    pub fn parse(s: &str) -> Visibility {
        if s == "private" { Visibility::Private } else { Visibility::Public }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandPolicy {
    /// Land as soon as there's no textual conflict; checks run on the default branch afterwards.
    PostMerge,
    /// Everything that lands on the default branch goes through the merge queue, which tests
    /// it (batched) before it lands.
    Queue,
}

impl LandPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            LandPolicy::PostMerge => "post_merge",
            LandPolicy::Queue => "queue",
        }
    }
    /// `required_checks` is what the queue used to be called; stored values migrate to `queue`.
    pub fn parse(s: &str) -> Option<LandPolicy> {
        match s {
            "post_merge" => Some(LandPolicy::PostMerge),
            "queue" | "required_checks" => Some(LandPolicy::Queue),
            _ => None,
        }
    }
}

/// A repository as stored in control.db. The API's [`Repo`] adds head and stats.
#[derive(Clone, Debug)]
pub struct RepoRow {
    pub id: String,
    pub owner_id: String,
    pub owner: String,
    /// Its owner's kind, from the owner's row.
    pub owner_kind: OwnerKind,
    pub name: String,
    pub description: Option<String>,
    pub visibility: Visibility,
    /// `native`, `github`, or the host kind of a repo connected to another host
    /// (`code_forge::HostKind`: `gitlab`, `bitbucket`, `bitbucket-dc`, `gitea`, `azure`, `git`).
    pub source: String,
    pub default_branch: String,
    pub land_policy: LandPolicy,
    pub required_checks: Vec<String>,
    /// How its pull requests may land (GitHub's merge button's methods): `rebase` and `squash`
    /// (`squash.rs`, `METHODS`), at least one.
    pub land_methods: Vec<String>,
    /// The one a pull request lands by unless it chose another of `land_methods`.
    pub default_land_method: String,
    /// GitHub link (phase 2), as stored.
    pub github: Option<Value>,
    /// Another host's link ([`crate::hosts::Remote`]), as stored.
    pub remote: Option<Value>,
    pub import: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
    /// The previews rules each project with the repo on its canvas requires (`required`, in
    /// [`PREVIEW_RULES`]), by project id, as roll previews last told roll code: they hold every
    /// change of the repo from its first head, preview or not ([`RepoRow::required_preview_rules`]).
    /// Each project tells only its own, and takes them back when its rules, its previews or the
    /// project go.
    pub preview_rules: std::collections::BTreeMap<String, Vec<String>>,
}

impl RepoRow {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// The previews rules that hold the repo's changes: every project's, in [`PREVIEW_RULES`]'
    /// order.
    pub fn required_preview_rules(&self) -> Vec<&'static str> {
        self.preview_rules_of(|_| true)
    }

    /// The previews rules of the projects `holds` says hold a change, in [`PREVIEW_RULES`]' order.
    pub fn preview_rules_of(&self, holds: impl Fn(&str) -> bool) -> Vec<&'static str> {
        PREVIEW_RULES.into_iter().filter(|r| self.preview_rules.iter().any(|(project, rules)| holds(project) && rules.iter().any(|x| x == r))).collect()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub merges_today: u64,
    pub merges_per_s: f64,
    pub queue_depth: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RepoStats {
    pub merges_today: u64,
    pub merges_per_s: f64,
    pub queue_depth: u64,
    pub changesets: u64,
    pub open_changes: u64,
    pub open_work: u64,
    pub contributors: u64,
    /// Merges per day, oldest first, for the last 30 days.
    pub merges_daily: Vec<u64>,
    /// Changes in the merge queue's batch being tested now (0: none).
    pub queue_batch: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Repo {
    pub id: String,
    pub owner: String,
    /// Whether its owner is a person or an org.
    pub owner_kind: OwnerKind,
    pub name: String,
    pub full_name: String,
    pub description: Option<String>,
    pub visibility: Visibility,
    pub source: String,
    pub default_branch: String,
    pub head: Option<String>,
    pub head_git: Option<String>,
    pub generation: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub land_policy: LandPolicy,
    /// How its pull requests may land, and the one they land by unless they chose another.
    pub land_methods: Vec<String>,
    pub default_land_method: String,
    pub required_checks: Vec<String>,
    pub clone_url: String,
    pub web_url: String,
    /// The GitHub App's link, as before `remote`; read `remote`.
    pub github: Option<Value>,
    /// Where the repo is also kept and how the mirror there is doing, the same shape for every
    /// host (GitHub's App included); `None` for a native repo.
    pub remote: Option<crate::hosts::Remote>,
    pub import: Option<Value>,
    pub languages: std::collections::BTreeMap<String, u64>,
    pub readme: Option<String>,
    pub stats: RepoStats,
    /// How many people starred it.
    pub stars_count: u64,
    /// Whether the person asking starred it (false for anyone who isn't a person).
    pub viewer_starred: bool,
    /// What it's filed under, sorted.
    pub topics: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeState {
    Open,
    Queued,
    Landed,
    Conflict,
    Closed,
}

impl ChangeState {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChangeState::Open => "open",
            ChangeState::Queued => "queued",
            ChangeState::Landed => "landed",
            ChangeState::Conflict => "conflict",
            ChangeState::Closed => "closed",
        }
    }
    pub fn parse(s: &str) -> Option<ChangeState> {
        Some(match s {
            "open" => ChangeState::Open,
            "queued" => ChangeState::Queued,
            "landed" => ChangeState::Landed,
            "conflict" => ChangeState::Conflict,
            "closed" => ChangeState::Closed,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Queued,
    Running,
    Success,
    Failure,
    Cancelled,
    Skipped,
}

impl CheckStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckStatus::Queued => "queued",
            CheckStatus::Running => "running",
            CheckStatus::Success => "success",
            CheckStatus::Failure => "failure",
            CheckStatus::Cancelled => "cancelled",
            CheckStatus::Skipped => "skipped",
        }
    }
    pub fn parse(s: &str) -> Option<CheckStatus> {
        serde_json::from_value(Value::String(s.into())).ok()
    }
    pub fn finished(&self) -> bool {
        !matches!(self, CheckStatus::Queued | CheckStatus::Running)
    }
}

/// The longest link a check or a commit status may carry.
pub const LINK_MAX: usize = 2048;

/// Whether `u` is a link a check or status may carry: an absolute `http://` or `https://` URL with
/// a host, at most [`LINK_MAX`] bytes. They come from outside reporters (a writer's or an agent's
/// token, a review app, an outside CI), and the dashboard and the hosts' statuses link them: a
/// `javascript:` or `data:` one would run for whoever clicks it. Checked when one is reported and
/// again when one is read, so a row stored before the rule links nothing.
pub fn web_link(u: &str) -> bool {
    u.len() <= LINK_MAX && url::Url::parse(u).is_ok_and(|p| matches!(p.scheme(), "http" | "https") && p.host_str().is_some_and(|h| !h.is_empty()))
}

/// [`web_link`]'s refusal, for the field `field`.
pub fn not_a_link(field: &str) -> String {
    format!("{field} must be an absolute http:// or https:// URL with a host, at most {LINK_MAX} characters")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    /// `runner`, `external` or `github`.
    pub source: String,
    pub url: Option<String>,
    pub summary: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    /// What roll CI decided for a runner check, and why (docs/code/ci-decisions.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    /// A model's read of a failure (the owner's model features on): advice for people, never
    /// what decides anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnosis: Option<Diagnosis>,
}

/// What a model made of a failed check, from its output's tail and the change's diff. Model
/// output: untrusted data, bounded when it's kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnosis {
    /// What failed, in a sentence.
    pub what: String,
    /// The likely cause.
    pub cause: String,
    /// Where to look: paths with why.
    pub look_at: Vec<LookAt>,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookAt {
    pub path: String,
    pub why: String,
}

impl Check {
    /// Whether it counts for a rule that requires it: passed, or skipped because the rule proves
    /// the paths it reads are untouched. A check left to a later stage, or not run because a
    /// check it needs failed, hasn't passed anything.
    pub fn satisfied(&self) -> bool {
        match self.status {
            CheckStatus::Success => true,
            // Only roll's own proof skips: a `skipped` with no decision (an external report, a
            // check the tree no longer declares) passes nothing.
            CheckStatus::Skipped => self.decision.as_ref().is_some_and(|d| matches!(d.kind, DecisionKind::Skipped | DecisionKind::Removed)),
            _ => false,
        }
    }

    /// Whether its result is the tree's own answer (roll CI decided to run it, and it passed,
    /// failed, or couldn't run because of what the tree's `roll.toml` asks for): not a timeout,
    /// a plan's failure, "required but not declared", or a run roll itself couldn't do, which say
    /// nothing of the tree. Only these excuse, are excused and blame a change.
    pub fn ran(&self) -> bool {
        matches!(self.status, CheckStatus::Success | CheckStatus::Failure) && self.decision.as_ref().is_some_and(|d| d.kind == DecisionKind::Run && !d.errored)
    }

    /// roll's runner couldn't run it (see [`Decision::errored`]).
    pub fn errored(&self) -> bool {
        self.decision.as_ref().is_some_and(|d| d.errored)
    }
}

/// roll CI's decision for one check on one head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub kind: DecisionKind,
    /// Why, for people and agents ("skipped: nothing under crates/** changed since …").
    pub reason: String,
    /// `reused`: the changeset whose pass stands for this run (`cs_…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// `deferred`: the stage that runs it instead (`queue` or `main`); `reused`: the stage the
    /// pass came from (`change`, `queue` or `main`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// It failed once and ran again, its history saying it's flaky.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retried: bool,
    /// roll couldn't run it (the runner, an image pull, its secrets): its result says nothing of
    /// the check, so it neither passes, excuses nor is excused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub errored: bool,
    /// It couldn't run because of what its tree's own `roll.toml` asks for (an image that doesn't
    /// exist, a secrets environment it may not have): the tree's failure, blamed like a failed
    /// run (bisected, reverted), but never retried, learned from or kept for reuse.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unrunnable: bool,
    /// The run record of this decision (`GET …/ci/runs/{run}`): its whole log, timings and cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u64>,
    /// `reused`, `tested_tree`: the run whose pass stands for this one, when it's still known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_run: Option<u64>,
    /// `reused`, `tested_tree` (and a skip since the default branch's last pass): the owner's own
    /// runner that pass ran on (its id); none: roll's own (docs/code/ci-runners.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_runner: Option<String>,
    /// `reused`: how many files the pass used, all of them the same here (docs/code/proofs.md);
    /// none: it stands by its `paths` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    /// `run`: a pass would have stood for it, and roll ran it anyway to check that it's right.
    /// roll pays for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// It runs (the reason says what made it).
    Run,
    /// Nothing it reads changed: the only skip that counts as passed.
    Skipped,
    /// Not run on a change's head because a check it needs didn't pass. Never passed: where a
    /// landing is decided (the queue, the default branch) it runs anyway.
    Blocked,
    /// A pass on the same inputs stands for it.
    Reused,
    /// This exact tree already passed it (the merge queue's batch, or a change's head).
    TestedTree,
    /// Left to a later stage that runs before (the merge queue) or right after (post-merge,
    /// with auto-revert) the tree lands.
    Deferred,
    /// The merge queue's batch no longer declares it, because a trusted change in that batch
    /// removed it from `roll.toml` (and no change in it owes the check as a deferral).
    Removed,
}

impl DecisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            DecisionKind::Run => "run",
            DecisionKind::Skipped => "skipped",
            DecisionKind::Blocked => "blocked",
            DecisionKind::Reused => "reused",
            DecisionKind::TestedTree => "tested_tree",
            DecisionKind::Deferred => "deferred",
            DecisionKind::Removed => "removed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewState {
    Creating,
    Running,
    Sleeping,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewPostgres {
    pub project_id: String,
    pub branch_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewRedis {
    pub db_id: String,
    /// The database it's a copy of (roll code's own previews; none in a record from before
    /// 2026-12-24).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// What stands in place of the reason of a failure for who can read the repo but not write to it.
pub const WHY_IS_FOR_WRITERS: &str = "People who can write to the repository see why.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preview {
    pub state: PreviewState,
    pub url: Option<String>,
    pub postgres: Option<PreviewPostgres>,
    pub redis: Option<PreviewRedis>,
    /// Why it failed, with what the app printed last: only for who can write to the repo.
    pub error: Option<String>,
    pub created_at: i64,
    /// A preview environment of the change's workspace project (roll previews,
    /// docs/previews.md): every service and a branch of every data resource. `None` for roll
    /// code's own single-container preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<PreviewEnvironment>,
}

impl Preview {
    /// The head it's up at: a preview environment `ready` or `sleeping` (a visit wakes it), else
    /// roll code's own preview running or asleep. `""` for a head it doesn't name.
    pub fn up_at(&self) -> Option<&str> {
        let up = match &self.environment {
            Some(e) => e.state == "ready" || e.state == "sleeping",
            None => matches!(self.state, PreviewState::Running | PreviewState::Sleeping),
        };
        up.then(|| self.environment.as_ref().and_then(|e| e.head.as_deref()).unwrap_or(""))
    }

    /// Whether `head` (a change's, `cs_…`) is the head `at` names ([`Preview::up_at`],
    /// [`Preview::failed_at`]): roll previews names a changeset by its bare id.
    pub fn is_head(at: &str, head: &str) -> bool {
        !at.is_empty() && at.trim_start_matches("cs_") == head.trim_start_matches("cs_")
    }

    /// The head it failed at: a preview environment `failed` (its retries stay failed), else roll
    /// code's own preview failing.
    pub fn failed_at(&self) -> Option<&str> {
        let failed = match &self.environment {
            Some(e) => e.state == "failed",
            None => self.state == PreviewState::Failed,
        };
        failed.then(|| self.environment.as_ref().and_then(|e| e.head.as_deref()).unwrap_or(""))
    }

    /// What its `error` says to who can read the repo but not write to it ([`crate::Code::seen_by`]).
    pub(crate) fn error_for_readers(&self) -> String {
        let what = if self.failed_at().is_some() { "This preview failed." } else { "Not all of this preview worked." };
        format!("{what} {WHY_IS_FOR_WRITERS}")
    }

    /// The head whose visual change waits for someone to accept it.
    pub fn visual_change_at(&self) -> Option<&str> {
        let v = self.environment.as_ref()?.visual_review.as_ref().filter(|v| v.state == "changed")?;
        Some(v.head.as_deref().unwrap_or(""))
    }

    /// The head at which its preview regressed against main's (routes slower, or errors new).
    pub fn regressions_at(&self) -> Option<&str> {
        // Up at its head (a push still deploying hasn't been compared at it).
        let e = self.environment.as_ref().filter(|e| matches!(e.state.as_str(), "ready" | "sleeping"))?;
        let any = e.slower_routes.as_ref().is_some_and(|s| !s.routes.is_empty()) || e.new_errors.as_ref().is_some_and(|n| n.total > 0);
        any.then(|| e.head.as_deref().unwrap_or(""))
    }
}

/// Main's code on a copy of a change's migrated data: how many pages it was asked for, and the
/// ones that answered on main's data but not on the change's, `(path, status, main's status)` (0:
/// no answer; the paths are the project's settings).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewMainOnChange {
    pub asked: u32,
    #[serde(default)]
    pub broke: Vec<(String, u16, u16)>,
}

/// A change's release rehearsed on today's data at its preview's head.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewRehearsal {
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What a change shows of its preview environment (roll previews' `Preview`, summed up).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewEnvironment {
    /// `pv_…`.
    pub id: String,
    pub slug: String,
    /// roll previews' state: `queued`, `awaiting_approval`, `creating`, `ready`, `sleeping`,
    /// `updating`, `failed` or `deleting`.
    pub state: String,
    pub services: Vec<PreviewServiceLink>,
    /// Whether anybody who has its address opens it (`access: public`). One that needs its link's
    /// token or a sign-in isn't, nor one whose record doesn't say (from before 2026-12-25): what its
    /// pages say then stays off a public repo ([`Preview::hide_values`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    /// The page the change is about, a path of the first service's (roll previews checked it;
    /// still host text to whatever writes it somewhere): where the pull request's link lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    pub resources: Vec<PreviewResourceLink>,
    /// A month asleep, and an hour in use, in USD.
    pub sleeping_usd_month: f64,
    pub active_usd_hour: f64,
    /// The preview on the dashboard.
    pub dashboard_url: Option<String>,
    /// What the pull request gets (the project's `github` rules).
    #[serde(default)]
    pub github: PreviewGithub,
    /// The changeset the preview is for: statuses and deployments are about it, not whatever the
    /// change's head is when they're sent. (After pushes that touched only ignored paths, its
    /// services run an earlier one.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// What the change did to the Postgres schema at `head` (`+ …` added, `- …` removed), once
    /// read; untrusted text (a fork's migrations name the objects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_changes: Option<Vec<String>>,
    /// What in `schema_changes` would hurt production when it lands (roll previews'
    /// `schema::risks`); untrusted text too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema_risks: Vec<String>,
    /// Other open changes whose previews' schema changes touch the same tables: `(branch,
    /// tables)`; untrusted text too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema_overlaps: Vec<(String, Vec<String>)>,
    /// How long the project's release (migrations) took on the preview's data at `head`, and at
    /// the run before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_ms: Option<i64>,
    /// The locks that release held that made others wait: `(table, mode, ms)` (roll previews'
    /// sampling; untrusted names: a fork's migrations make the tables).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release_locks: Vec<(String, String, i64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_before_ms: Option<i64>,
    /// Main's code on a copy of this head's migrated data (roll previews).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_on_change: Option<PreviewMainOnChange>,
    /// A signed, expiring link to the first service's screenshot (public previews only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_url: Option<String>,
    /// When the preview goes (ms: its TTL, or a keep, running out), once that's close (a day ahead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// The changes the project's other repos run at in this preview, in place of their usual
    /// heads (`@roll preview with acme/api#481`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<PreviewWith>,
    /// Earlier pushes still reachable (newest first): the service, the changeset it runs, its URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<PreviewEarlier>,
    /// Production's browser checks on this head: each one's service, name and state
    /// (`pending`, `passed`, `failed`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browser_checks: Vec<PreviewBrowserCheck>,
    /// Whether `browser_checks` were read at `head`: until they are, none isn't production having
    /// none (a new head has none until its preview is up and they're read).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser_checks_read: bool,
    /// The project's rule for them (`check`: the `roll/browser-checks` status; `required`: also a
    /// blocker), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_checks_rule: Option<String>,
    /// How much the first service's page changed since the screenshot at an earlier head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_change: Option<PreviewVisualChange>,
    /// How fast the first service's page loaded at this head (and its load at the head before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_speed: Option<PreviewPageSpeed>,
    /// What went wrong while that page loaded (the page's own words: untrusted, one line each).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_health: Option<PreviewPageHealth>,
    /// What a screen reader can't name on that page, and what the document misses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_a11y: Option<PreviewPageA11y>,
    /// Its first page's own links that are broken, of those checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_links: Option<PreviewPageLinks>,
    /// Its routes (from its traces) clearly slower than the same routes on main's preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slower_routes: Option<PreviewSlowerRoutes>,
    /// Its error groups (from its services' output) that main's preview doesn't have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_errors: Option<PreviewNewErrors>,
    /// The requests its preview and main's served lately, asked of both again at this head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<PreviewReplay>,
    /// Its secret values its pages serve, by name and path (never the value).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub served_secrets: Vec<PreviewServedSecret>,
    /// What its latest screenshot run left out (pages past a run's ten, stories past forty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<PreviewSkipped>,
    /// How much its page differs from the project's preview of the default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_change: Option<PreviewBaseChange>,
    /// A public preview's picture of where that is, signed and expiring (as `screenshot_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_url: Option<String>,
    /// The project's other pages (`checks.pages`): errors, change since the push before, and
    /// against the default branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<PreviewPageCheck>,
    /// How slow and heavy its first page may get (`roll/speed`), when the project set a budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_budget: Option<PreviewSpeedBudget>,
    /// The project's rule for regressions against main's preview (`check`: the `roll/regressions`
    /// status), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regressions: Option<String>,
    /// Who accepted its regressions at this head (not its author, for `required`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regressions_accepted_by: Option<String>,
    /// Whether its preview was compared with main's at its head (errors, and routes with traces).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regressions_compared: bool,
    /// The branch its change is into, when that isn't the default branch ([`Change::base_branch`],
    /// as its preview read it): its comparisons are with that branch's preview when the project
    /// has one, else main's, each naming the branch it was made with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The project's rule for its release at each head (`check`, `required`), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_checks: Option<String>,
    /// Its release rehearsed on the parents' data as it is now, at `head` (`ok` null while it
    /// waits; `error` one line, masked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rehearsal: Option<PreviewRehearsal>,
    /// The `roll/visual` status (the project's `github.visual_review`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_review: Option<PreviewVisualReview>,
    /// The `roll/sign-off` status (the project's `sign_off`): who it asks and who has signed off
    /// on its preview at `head`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_off: Option<PreviewSignOff>,
    /// The project's `notes` rule (`check`: the `roll/notes` status; `required`: also a blocker)
    /// and the notes on its preview's pages nobody resolved, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_notes: Option<PreviewOpenNotes>,
    /// The notes left with the preview page's Feedback button that nobody resolved (the newest
    /// first, a few): untrusted text, and a public preview's signed picture of each one's element.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<PreviewNoteLink>,
    /// The Linear issues the change names (`ENG-123` in its title, or at the start of its
    /// branch's last part, as Linear's own branch names and roll's Linear agent's changes do):
    /// for an automation that links the preview on the issue (the Linear template "Preview on the
    /// Linear issue"). At most 3.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
}

/// A change's preview's sign-off under the project's `sign_off` rule (roll previews' "A sign-off
/// from the people you name"): the people asked at `head`, by their roll handles, those who
/// signed off there and those still to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSignOff {
    /// `pending` (its preview isn't up at `head` yet: nobody was asked), `nobody` (nobody named
    /// can be asked: its author, or no longer the project's), `waiting` or `signed`.
    pub state: String,
    /// Required to land in roll (`Code::blockers`), not only a status.
    #[serde(default)]
    pub required: bool,
    pub head: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
}

/// A change's preview's open notes under the project's `notes` rule: every note nobody resolved,
/// the team's and guests' alike; `outside` of them from outside the team (a share link's guest, a
/// fork's preview).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewOpenNotes {
    pub required: bool,
    pub open: u32,
    pub outside: u32,
}

impl PreviewOpenNotes {
    /// "2 open notes (1 from outside the team)": how many, and how many of them nobody on the
    /// team wrote, so a reader knows whose words hold the change.
    pub fn said(&self) -> String {
        let n = if self.open == 1 { "1 open note".to_string() } else { format!("{} open notes", self.open) };
        match self.outside {
            0 => n,
            o if o == self.open => format!("{n} (from outside the team)"),
            o => format!("{n} ({o} from outside the team)"),
        }
    }
}

/// The project's previews rules that can hold a change (`required`), by their blockers' kinds,
/// in the order the blockers say them.
pub const PREVIEW_RULES: [&str; 6] = ["visual", "notes", "release", "browser", "regressions", "sign_off"];

impl PreviewEnvironment {
    /// The project's previews rules this environment carries as `required` ([`PREVIEW_RULES`]).
    pub fn required_rules(&self) -> Vec<&'static str> {
        let on = |rule: &str| match rule {
            "visual" => self.visual_review.as_ref().is_some_and(|v| v.required),
            "notes" => self.open_notes.as_ref().is_some_and(|n| n.required),
            "release" => self.release_checks.as_deref() == Some("required"),
            "browser" => self.browser_checks_rule.as_deref() == Some("required"),
            "sign_off" => self.sign_off.as_ref().is_some_and(|s| s.required),
            _ => self.regressions.as_deref() == Some("required"),
        };
        PREVIEW_RULES.into_iter().filter(|r| on(r)).collect()
    }
}

/// What its last preview environment said of a change that has none now (docs/previews.md, "When
/// a change has no preview"), for the project's `required` previews rules to read
/// ([`RepoRow::required_preview_rules`]): `[skip preview]`, the `no-preview` label, a TTL or a
/// delete take the preview away, not the rule. Kept off the API (its blockers say it).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewHold {
    /// Its last environment as the rules read it (links and untrusted text left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<PreviewEnvironment>,
    /// The projects whose own filters left it out (`ignore_paths`, `paths`, `skip_authors`), by
    /// project, at the head roll previews read: no preview is coming, so their rules don't hold
    /// it at that head. Never what its author chose (`[skip preview]`, `no-preview`, its branch).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub left_out: std::collections::BTreeMap<String, PreviewLeftOut>,
}

/// A project's filters left a change out at `head`: `why` names the filter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewLeftOut {
    pub head: String,
    pub why: String,
}

impl PreviewHold {
    /// The hold once the change's preview `gone` went: what it said.
    pub fn after(gone: &PreviewEnvironment) -> PreviewHold {
        let last = PreviewEnvironment {
            services: Vec::new(),
            page: None,
            resources: Vec::new(),
            screenshot_url: None,
            diff_url: None,
            with: Vec::new(),
            earlier: Vec::new(),
            pages: Vec::new(),
            notes: Vec::new(),
            served_secrets: Vec::new(),
            schema_changes: None,
            schema_risks: Vec::new(),
            schema_overlaps: Vec::new(),
            ..gone.clone()
        };
        PreviewHold { last: Some(last), left_out: Default::default() }
    }
}

/// A note on a preview's page, as roll code's surfaces show it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewNoteLink {
    pub path: String,
    pub note: String,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_url: Option<String>,
}

/// 0 is no limit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewSpeedBudget {
    pub load_ms: u32,
    pub bytes: u64,
    /// Largest contentful paint; 0 is no limit.
    #[serde(default)]
    pub lcp_ms: u32,
    /// Cumulative layout shift; 0 is no limit.
    #[serde(default)]
    pub cls: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewVisualReview {
    /// `unchanged`, `changed` (waiting for someone to accept it), `accepted`, or `refused`
    /// (someone refused a page at this head; `by` is who, `reason` why).
    pub state: String,
    pub branch: String,
    pub percent: f64,
    pub by: Option<String>,
    /// Required to land in roll (`Code::blockers`), not only a status.
    #[serde(default)]
    pub required: bool,
    /// The head whose screenshots it's about (what an acceptance names).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Each page that differs, and who accepted it at this head (with `untaken`, one more at
    /// [`UNTAKEN_STORIES`]: those stories, accepted as not taken).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<PreviewPageReview>,
    /// Stories the change touched that its preview's run didn't take: unreviewed.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub untaken: u32,
    /// Refused: why (one line).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Each of the project's flows replayed at its head (docs/previews.md, "Flows"): `passed`,
    /// `failed` (its checkpoint then waits in `pages`, `failed` set), `broken_on_main` (main's
    /// same steps fail the same way: holds nothing), `stopped` (by roll, before a value to give)
    /// or `flaky` (failed on timing, passed when replayed once more: holds nothing).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<PreviewFlowResult>,
    /// The other engines the flows didn't replay in at its head, and why (Percy's "browser not
    /// captured"): said on the comment, never a blocker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines_missed: Vec<PreviewEngineMissed>,
}

/// Another engine the flows didn't replay in at a change's head.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewEngineMissed {
    /// `firefox`, `webkit` or `webkit-phone`.
    pub engine: String,
    /// `copies` (copies of the data couldn't be made), `broke` (its run broke), `out_of_time`
    /// (the flows' 10 minutes ran out first), `nothing_back` (none of its checkpoints came back)
    /// or `own_data` (the flows ran on the preview's own data).
    pub why: String,
}

impl PreviewEngineMissed {
    /// "Firefox: its run broke".
    pub fn said(&self) -> String {
        let why = match self.why.as_str() {
            "copies" => "copies of the data couldn't be made for its run",
            "broke" => "its run broke",
            "out_of_time" => "the flows' 10 minutes ran out first",
            "nothing_back" => "its run brought back none of its checkpoints",
            "own_data" => "the flows ran on the preview's own data, which another engine would write into again",
            _ => "it didn't come back",
        };
        format!("{}: {why}", engine_name(&self.engine))
    }
}

/// How an engine is named in words: `Firefox`, `WebKit`, `WebKit at a phone's size`.
pub fn engine_name(engine: &str) -> String {
    match engine {
        "firefox" => "Firefox".into(),
        "webkit" => "WebKit".into(),
        "webkit-phone" => "WebKit at a phone's size".into(),
        e => e.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(20).collect(),
    }
}

/// A flow's result on a change's preview.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewFlowResult {
    pub name: String,
    /// The engine it replayed in, when not Chromium (`firefox`, `webkit`, `webkit-phone`): each engine's replay
    /// is a result of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    pub state: String,
    /// Failed or broken on main: the step (1 on) and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Its first try failed on timing and it was replayed once more: how that try failed
    /// ("step 3: its 20 s were up"). Flaky, or failed on both tries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<String>,
    /// Flaky here where main never was: how many of main's runs of its steps there are, none of
    /// them flaky (the change may have made it slower; said, never held).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steady_on_main: Option<u32>,
    /// Not replayed at this head (nothing its run starts from changed since): the head whose
    /// result it keeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_from: Option<String>,
    /// Why it wasn't replayed: `unchanged` (nothing its run starts from changed) or
    /// `not_its_code` (its service was rebuilt, but none of the files the push touches is one its
    /// run's flows ran on main).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_why: Option<String>,
    /// `needs_sign_in`: the service its flows ran on signed out, which has no sign-in for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    /// In quarantine in its engine (flaky on main often enough lately): it runs and reports, and
    /// holds nothing. `[flaky, runs]`: how many of main's last runs needed a second try.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantined: Option<[u32; 2]>,
}

/// A visual review's entry (`pages[].path`) for the stories the change touched that the run
/// didn't take: accepted as not taken, like a page.
pub const UNTAKEN_STORIES: &str = "stories:untaken";

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// One page of a visual review (`path` `""`: the first page).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewPageReview {
    pub path: String,
    pub percent: f64,
    pub by: Option<String>,
    /// It moves by itself (two captures a second apart differ): the difference may be only that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unstable: bool,
    /// A flow's checkpoint under review because its flow failed there where main's didn't:
    /// "step 4: click #pay: nothing matched".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl PreviewVisualReview {
    /// A failed flow's checkpoint nobody accepted: its flow's name, the engine it failed in when
    /// not Chromium (" in Firefox", said after the name, never inside a code span) and what it says.
    pub fn flow_failed(&self) -> Option<(&str, String, &str)> {
        self.pages.iter().filter(|p| p.by.is_none()).find_map(|p| {
            let key = p.path.strip_prefix("flow:")?;
            let (key, engine) = key.split_once('@').map_or((key, None), |(k, e)| (k, Some(e)));
            let name = key.rsplit_once('.')?.0;
            let inn = engine.map(|e| format!(" in {}", engine_name(e))).unwrap_or_default();
            Some((name, inn, p.failed.as_deref()?))
        })
    }

    /// How many stories the change touched weren't taken, when nobody accepted them as not taken.
    pub fn untaken_waiting(&self) -> Option<u32> {
        (self.untaken > 0 && self.pages.iter().any(|p| p.path == UNTAKEN_STORIES && p.by.is_none())).then_some(self.untaken)
    }

    /// Whether a page (not the untaken stories) still waits for someone.
    pub fn pages_waiting(&self) -> bool {
        self.pages.iter().any(|p| p.path != UNTAKEN_STORIES && p.by.is_none())
    }

    /// `(accepted, changed)` pages, when some but not all are accepted.
    pub fn partly(&self) -> Option<(usize, usize)> {
        let done = self.pages.iter().filter(|p| p.by.is_some()).count();
        (done > 0 && done < self.pages.len()).then_some((done, self.pages.len()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewPageCheck {
    /// A path, `@<width>`, or `state:<name>` (a page state roll previews reaches by its steps).
    pub path: String,
    pub errors: u32,
    pub percent: Option<f64>,
    pub base_percent: Option<f64>,
    /// Its accessibility problems, SEO problems (roll's words) and broken links, as the first
    /// page's are read, and what of each is new against the branch's page at the same path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y_problems: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seo: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_links: Vec<PreviewBrokenLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y_added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links_added: Option<u32>,
    /// A page state's step that found nothing (the state taken as it was then). Untrusted: the
    /// page's own selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewBaseChange {
    pub branch: String,
    pub percent: f64,
    pub phone_percent: Option<f64>,
    /// How long the branch's first page took to load where it was compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<u32>,
    /// Its largest contentful paint there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lcp_ms: Option<u32>,
    /// Accessibility problems its first page has that the branch's didn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y_added: Option<u32>,
    /// Errors and failed requests past the branch's while its first page loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors_added: Option<u32>,
    /// Its first page's words against the branch's, by line (untrusted: the page's own text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<PreviewTextDiff>,
    /// Broken links its first page has that the branch's didn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links_added: Option<u32>,
    /// SEO problems its first page has that the branch's didn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seo_added: Option<u32>,
    /// Its API's operations (`GET /users/{id}`) against the branch's, from the OpenAPI document
    /// roll previews reads (`checks.openapi`): `removed` is what callers of the branch's find
    /// gone. Untrusted: the change's own document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<PreviewTextDiff>,
    /// What it breaks inside the operations both keep (a parameter that becomes required, a
    /// response field that goes, …): a sentence each, by operation. Untrusted text too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_breaking: Vec<String>,
    /// The branch's OpenAPI document was read and the change's wasn't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub api_unread: bool,
    /// Its endpoints' times (roll previews' `checks.endpoints`, the median of 10 GETs) against
    /// the branch's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<PreviewEndpoint>,
}

/// What a preview's screenshot run left out: pages by path, how many stories and the first few
/// by id (the ids are the preview's code's: untrusted).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewSkipped {
    #[serde(default)]
    pub pages: Vec<String>,
    #[serde(default)]
    pub stories: u32,
    #[serde(default)]
    pub first_stories: Vec<String>,
}

/// One of a preview's secret values its pages serve: its name and where.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewServedSecret {
    pub key: String,
    pub path: String,
}

/// Error groups the branch's preview doesn't have: how many, and the most frequent few. A title
/// is the preview's code's words (untrusted, masked), empty for who may be anybody.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewNewErrors {
    pub branch: String,
    pub total: usize,
    pub errors: Vec<PreviewNewError>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewNewError {
    pub service: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

/// The same requests asked of a change's preview and of main's: how many both ran, and the ones
/// the change's answers differently (at most [`PreviewReplay::MAX`] of `differs`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewReplay {
    pub asked: usize,
    pub differs: usize,
    pub differ: Vec<PreviewReplayed>,
}

impl PreviewReplay {
    pub const MAX: usize = 10;
}

/// One request that answers differently: its status on each (0: no answer), and the top-level
/// fields of main's JSON answer this one hasn't. The path and fields are the preview's code's
/// words (untrusted, masked).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewReplayed {
    pub service: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub main_status: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

/// Routes slower than on the branch's preview, the slowest against it first. A route's name is
/// the preview's code's words (untrusted).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewSlowerRoutes {
    pub branch: String,
    pub routes: Vec<PreviewSlowerRoute>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewSlowerRoute {
    pub name: String,
    pub p50_ms: u64,
    pub main_p50_ms: u64,
    /// The span inside it whose time grew most against the branch's preview: `(name, ms, the
    /// branch's ms)`. A name is the preview's code's words (untrusted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grew: Option<(String, u64, u64)>,
    /// The project's budget for it, when its p50 is over it (roll previews' `checks.budget.routes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_ms: Option<u64>,
}

/// One endpoint's time against the branch's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewEndpoint {
    pub path: String,
    pub ms: u32,
    /// The last GET's status (0: no answer).
    pub status: u16,
    pub main_ms: Option<u32>,
    /// Slower than the branch's by half again and by more than 20 ms.
    pub slower: bool,
    /// What its JSON answer lost against the branch's: fields gone, types widened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shape_changes: Vec<PreviewShapeChange>,
}

/// A field of an endpoint's JSON answer the branch's has and this one doesn't (`now: None`), or
/// whose type widened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewShapeChange {
    pub path: String,
    pub main: String,
    pub now: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewPageLinks {
    pub checked: u32,
    /// `{path, status}` (status 0: no answer); paths are the page's own.
    pub broken: Vec<PreviewBrokenLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewBrokenLink {
    pub path: String,
    pub status: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewTextDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub added_n: usize,
    pub removed_n: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewPageA11y {
    /// `images`, `fields`, `buttons`, `links`: a count and the first one's markup (untrusted).
    pub issues: Vec<PreviewA11yIssue>,
    pub lang: bool,
    pub title: bool,
    /// Its SEO problems, in roll's words ("no meta description").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seo: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewA11yIssue {
    /// `images`, `fields`, `buttons`, `links`, or an axe-core rule id (`color-contrast`).
    pub kind: String,
    pub count: u32,
    pub first: Option<String>,
    /// axe-core's impact: `minor`, `moderate`, `serious` or `critical`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<String>,
    /// axe-core's words for the rule: untrusted (the page's session), shown as text, never in a
    /// comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewPageHealth {
    pub errors: u32,
    pub first_error: Option<String>,
    pub failed: u32,
    pub first_failed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewPageSpeed {
    pub ttfb_ms: u32,
    pub fcp_ms: Option<u32>,
    pub load_ms: u32,
    pub bytes: u64,
    /// The load at the head before, to compare.
    pub before_load_ms: Option<u32>,
    /// Core Web Vitals: largest contentful paint and cumulative layout shift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lcp_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cls: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewVisualChange {
    /// The head of the screenshot before.
    pub since: String,
    /// The share of pixels that changed, in percent.
    pub percent: f64,
    /// The same at a phone's width, when both screenshots had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone_percent: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewBrowserCheck {
    pub service: String,
    pub name: String,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewEarlier {
    pub service: String,
    pub head: String,
    pub url: String,
    /// It runs on its own copy of the data, as its head left it (else the preview's).
    #[serde(default)]
    pub own_data: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewGithub {
    pub comment: bool,
    pub status: bool,
    pub deployment: bool,
}

impl Default for PreviewGithub {
    fn default() -> Self {
        PreviewGithub { comment: true, status: true, deployment: true }
    }
}

/// Another change whose head some of a preview's services run (roll previews' `With`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewWith {
    /// The services that run it (none yet, until its repo's are deployed).
    pub services: Vec<String>,
    /// The change as people call it (`acme/api#481`): a repo's name and a number.
    pub change: String,
    /// Its head: what those services run.
    pub head: String,
    /// Where the change is shown (its merge request on its host, else its page in roll).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewServiceLink {
    pub name: String,
    pub url: String,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewResourceLink {
    pub kind: String,
    pub parent: String,
    pub r#ref: Option<String>,
    /// What of the parent's data the preview gets: `none`, `masked` or `real` (as it is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

/// Why a change can't land (or be queued) right now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    /// `state`, `draft`, `untrusted`, `checks`, `needs_approval`, `needs_codeowner`, `rules_unread`, `secret_unread`, `paths_unknown`,
    /// `changes_requested`, `unresolved_threads`, `review_pending`, `review_required` or
    /// `secret_leak` (the change adds a roll secrets value; docs/secrets.md) or `secret_unstored`
    /// (a credential roll secrets doesn't hold, when the repo's `roll.toml` blocks them; a notice
    /// otherwise) or `strict` (a protected path its checks haven't passed on yet) (more kinds may be added; show unknown ones by their message).
    pub kind: String,
    pub message: String,
    /// The roll secrets key a `secret_leak` blocker or `secret_missing` notice is about, and the
    /// environments: where the dashboard links to fix it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<String>,
    /// `secret_unstored`: where the credential is (path and 1-based line) and its fingerprint (what
    /// `.roll/secrets-allow` names to keep it); never its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// `secret_unstored`: whether the credential works, as its provider answered, when the
    /// project's roll secrets validity checks are on (docs/secrets.md, "Is it live?").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validity: Option<CredentialValidity>,
    /// `secret_leak`: where a person may rotate the key from the notice (roll secrets' rotate
    /// route, as them): a managed credential, in a project that doesn't rotate leaked keys on its
    /// own. Empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rotate: Vec<RotateAt>,
}

/// A leaked key's place in roll secrets, where it can be rotated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotateAt {
    pub environment: String,
    pub folder: String,
}

/// A credential's validity as its provider answered (roll secrets' validity checks): never its
/// value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialValidity {
    pub fingerprint: String,
    /// `live`, `invalid` (revoked, deleted or never real) or `unknown`.
    pub result: String,
    /// The provider's account it belongs to (an AWS account, a GitHub login, a Slack team).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// When the provider answered (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// A live credential whose kind roll can rotate for you: `aws-iam` (roll secrets' AWS IAM
    /// users) or `github-app` (a project's GitHub App tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotator: Option<String>,
}

impl Blocker {
    pub fn new(kind: &str, message: impl Into<String>) -> Blocker {
        Blocker { kind: kind.into(), message: message.into(), key: None, environments: Vec::new(), path: None, line: None, fingerprint: None, validity: None, rotate: Vec::new() }
    }

    /// One about roll secrets key `key` in `environments`.
    pub fn secret(kind: &str, message: impl Into<String>, key: &str, environments: Vec<String>) -> Blocker {
        Blocker { key: Some(key.into()), environments, ..Blocker::new(kind, message) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lane {
    Urgent,
    Normal,
}

impl Lane {
    pub fn as_str(&self) -> &'static str {
        match self {
            Lane::Urgent => "urgent",
            Lane::Normal => "normal",
        }
    }
    pub fn parse(s: &str) -> Option<Lane> {
        serde_json::from_value(Value::String(s.into())).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryState {
    /// In line.
    Waiting,
    /// Part of the batch being tested.
    Testing,
    /// Part of a batch that failed, being split to find the change that broke it.
    Bisecting,
    /// Tested; the batch is being landed.
    Landing,
    /// Taken out of the queue: it conflicted, failed the queue's checks or stopped being
    /// mergeable. `error` says why.
    Ejected,
    Landed,
}

impl EntryState {
    pub fn as_str(&self) -> &'static str {
        match self {
            EntryState::Waiting => "waiting",
            EntryState::Testing => "testing",
            EntryState::Bisecting => "bisecting",
            EntryState::Landing => "landing",
            EntryState::Ejected => "ejected",
            EntryState::Landed => "landed",
        }
    }
    pub fn parse(s: &str) -> Option<EntryState> {
        serde_json::from_value(Value::String(s.into())).ok()
    }
    /// Still in the queue.
    pub fn active(&self) -> bool {
        !matches!(self, EntryState::Ejected | EntryState::Landed)
    }
}

/// A change's place in the merge queue (the latest time it was queued).
#[derive(Clone, Debug, Serialize)]
pub struct QueueInfo {
    /// The queue entry's id.
    pub id: String,
    /// 1-based, counting the batch being tested first; `None` once it left the queue.
    pub position: Option<u64>,
    pub lane: Lane,
    pub state: EntryState,
    /// Why it left the queue (a reason, one line).
    pub error: Option<String>,
    /// The failing checks' output (log tail) behind `error`, when there is one.
    pub output: Option<String>,
    /// The batch it's being tested in.
    pub batch: Option<String>,
    pub enqueued_at: i64,
    pub enqueued_by: Option<String>,
    pub finished_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConflictInfo {
    pub paths: Vec<String>,
    pub head: String,
}

/// A revision of a change: each push (or `revise`) moved its head, and its base with it.
#[derive(Clone, Debug, Serialize)]
pub struct ChangeRevision {
    pub revision: i64,
    pub base: String,
    pub head: String,
    pub created_at: i64,
    /// The first line of its head's message (GitHub's commits list); empty when it can't be read.
    pub summary: String,
    /// The change is an outsider's (a fork's pull request): MCP's lockdown withholds the summary.
    pub outside: bool,
    /// Who pushed it (revisions after the first, since this was kept): a person, or their agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<RevisionBy>,
    /// As stored: a `Credit` (`<owner id>` or `agent:<owner id>`), read into `by`.
    #[serde(skip)]
    pub pushed_by: Option<String>,
}

/// Something that happened to a change besides its pushes and comments (its timeline's lines):
/// `labeled`/`unlabeled` {label}, `renamed` {from, to}, `draft`, `ready`, `queued` {lane},
/// `dequeued`, `closed`, `reopened`, `retargeted` {from, to} (its host's merge request's base
/// branch changed).
#[derive(Clone, Debug, Serialize)]
pub struct ChangeEvent {
    pub seq: i64,
    pub kind: String,
    pub at: i64,
    /// Who did it, by their roll code name now (a person; none for an agent, the queue, a host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub data: serde_json::Value,
    /// The change is an outsider's (a fork's pull request): MCP's lockdown withholds its text.
    pub outside: bool,
}

/// Who pushed a revision: their roll code name, and whether their agent did it.
#[derive(Clone, Debug, Serialize)]
pub struct RevisionBy {
    pub name: String,
    pub agent: bool,
}

/// The bot that opened a change (docs/code/bots.md §4.3, §4.7): its handle and owner, or for a
/// person's own bot outside their own space only `via`, its person's name ("@ana's bot", nothing to
/// open). All three empty: a bot deleted since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeBot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// Auto-land on a change: who turned it on (it lands as theirs once nothing holds it and its
/// checks pass).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoLand {
    pub by: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub id: String,
    pub repo_id: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author: String,
    pub state: ChangeState,
    pub base: String,
    pub head: String,
    pub revision: u64,
    pub work_item: Option<String>,
    /// The git branch it was pushed as, if any.
    pub branch: Option<String>,
    /// The branch its host's merge request is into, when that isn't the repo's default branch (a
    /// stack's lower branch, a release branch): `base` is where it left that branch, its preview
    /// compares with that branch's, and roll never lands it ([`Change::into_blocker`]): its host
    /// does. `None`: into the default branch, as every change made in roll is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The merge request's number and URL on the repo's host (any host; the names are from when
    /// GitHub was the only one). Read [`Change::origin`].
    pub github_pr: Option<u64>,
    pub github_url: Option<String>,
    /// The host's merge request it came from.
    pub origin: Option<Origin>,
    /// `false` for a pull request from a fork: someone without write access wrote it, so roll
    /// doesn't run its checks or start its preview on its own (a writer can still ask for one).
    pub trusted: bool,
    /// A writer approved running this untrusted change's current head (checks, preview, queue).
    pub run_approved: bool,
    /// Written by someone outside the repo (`!trusted`): roll's MCP server in lockdown
    /// (`?lockdown=1`) withholds its text from a model.
    pub outside: bool,
    /// Not ready: it can't be queued or landed.
    pub draft: bool,
    /// When it landed or was closed; none while it's open (and on changes that ended before it was kept).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// Who landed or closed it, by name (a person's hand; none for an agent, the queue or the server).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
    /// A bot opened it: which, as its repo's readers may see it ([`ChangeBot`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<ChangeBot>,
    /// `bot` as stored: the bot's id.
    #[serde(skip)]
    pub bot_id: Option<String>,
    /// Auto-land on (`auto_land.rs`): who turned it on, by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_land: Option<AutoLand>,
    /// Who turned auto-land on, an owner id (whose landing it is).
    #[serde(skip)]
    pub auto_land_by: Option<String>,
    /// How landing it lands it: `squash` (GitHub's "Squash and merge": one commit, its title and
    /// number); none: its commits as they are, rebased onto the default branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub land_method: Option<String>,
    /// The person who answers for it (GitHub's assignee): someone who reads its repo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<WorkPerson>,
    /// `assignee` as stored: the person's owner (`own_…`).
    #[serde(skip)]
    pub assignee_id: Option<String>,
    /// The repo's milestone it's in (`milestones.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneRef>,
    /// Its labels (a GitHub pull request's, or set with `PATCH`); roll previews reads
    /// `preview` and `no-preview`.
    #[serde(default)]
    pub labels: Vec<String>,
    pub checks: Vec<Check>,
    pub preview: Option<Preview>,
    /// What the project's `teardown` said when it failed as the change's preview went (its exit code
    /// and its output's tail, the change's code's words). Who can't write to the repo is only told
    /// that it failed ([`WHY_IS_FOR_WRITERS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_teardown: Option<String>,
    /// What holds it under its project's previews rules while it has no preview environment.
    #[serde(skip)]
    pub preview_hold: Option<PreviewHold>,
    /// The account the host says opened its merge request (GitHub's `user.login`, never roll's own
    /// App; another host's as `hosts::ingest::Side::opener` says): the only author host-checked. `author` is whatever the change was made with (an API body's
    /// `author`, a pushed commit's author name), so roll previews' `skip_authors` releases a
    /// project's `required` rules only for this one.
    #[serde(skip)]
    pub github_author: Option<String>,
    pub landed_as: Option<String>,
    pub conflict: Option<ConflictInfo>,
    pub queue: Option<QueueInfo>,
    /// Why it can't land right now (empty: it can).
    pub blockers: Vec<Blocker>,
    /// What it should know but needn't block on: `secret_missing` (it reads an environment
    /// variable a roll secrets environment doesn't set; docs/secrets.md).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Blocker>,
    /// Its review state under the repo's rules.
    pub review: Option<crate::review::ReviewSummary>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Change {
    /// Why roll doesn't land it, when it's into another branch than the repo's default
    /// (`base_branch`): roll's lander and merge queue land on the default branch only, so its
    /// host merges it (the `base_branch` blocker, which no bypass lands over).
    pub fn into_blocker(&self, r: &RepoRow) -> Option<Blocker> {
        // A repo whose default branch became this one since: into the default branch after all.
        let into = self.base_branch.as_deref().filter(|b| *b != r.default_branch)?;
        let host = self.origin.as_ref().map_or("its host", |o| o.host.display());
        Some(Blocker::new("base_branch", format!("into {into}, not {}: roll lands on {} only, so it's merged on {host}", r.default_branch, r.default_branch)))
    }

    /// The revert roll opened for what broke the default branch. An account on a host can be named
    /// roll too: a merge request it opened is its own.
    pub fn is_rolls_revert(&self) -> bool {
        self.author == "roll" && self.github_author.is_none() && self.title.starts_with("Revert: ")
    }

    /// Its check named `name`: roll's runner's when there is one (an external report of the
    /// same name never stands for it), else another source's.
    pub fn check(&self, name: &str) -> Option<&Check> {
        self.checks.iter().find(|k| k.name == name && k.source == "runner").or_else(|| self.checks.iter().find(|k| k.name == name))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkState {
    Open,
    Claimed,
    Review,
    Done,
    Closed,
}

impl WorkState {
    pub fn as_str(&self) -> &'static str {
        match self {
            WorkState::Open => "open",
            WorkState::Claimed => "claimed",
            WorkState::Review => "review",
            WorkState::Done => "done",
            WorkState::Closed => "closed",
        }
    }
    pub fn parse(s: &str) -> Option<WorkState> {
        serde_json::from_value(Value::String(s.into())).ok()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkItem {
    pub id: String,
    pub repo_id: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub priority: i64,
    pub state: WorkState,
    pub source: String,
    /// The issue's URL on the repo's host (any host). Read [`WorkItem::origin`].
    pub github_url: Option<String>,
    /// The host's issue it came from (`source` is `<host>#<number>`).
    pub origin: Option<Origin>,
    /// Opened by someone who can't push to the repo (a GitHub issue anyone could open): roll's
    /// MCP server in lockdown (`?lockdown=1`) withholds its text from a model.
    pub outside: bool,
    pub claimed_by: Option<String>,
    pub lease_until: Option<i64>,
    /// The person who answers for it (roll bots, docs/code/bots.md §5.3).
    pub assignee: Option<WorkPerson>,
    /// The bot that does it, under the assignee.
    pub delegate: Option<WorkPerson>,
    /// The person who opened it (GitHub's "ana opened this issue"); none for an import or a bot's.
    pub author: Option<WorkPerson>,
    #[serde(skip)]
    pub opened_by: Option<String>,
    /// The issue (its number, same repo) it was closed as a duplicate of.
    pub duplicate_of: Option<i64>,
    /// The repo's milestone it's in (`milestones.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneRef>,
    /// How many of the issues it waits on aren't done or closed (a list's "blocked" mark).
    pub blocked: u32,
    /// `assignee` as stored: the person's owner (`own_…`).
    #[serde(skip)]
    pub assignee_id: Option<String>,
    /// `delegate` as stored: the bot's id.
    #[serde(skip)]
    pub delegate_id: Option<String>,
    pub changes: Vec<String>,
    /// The same changes named (number, title, state), for a page to show them.
    pub linked: Vec<LinkedChange>,
    /// The goal it's part of (roll bots, docs/code/bots.md §5.7).
    pub parent_id: Option<String>,
    /// Its acceptance criteria: `[{id, text, check}]`.
    pub acceptance: serde_json::Value,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A change an issue links (`WorkItem.linked`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LinkedChange {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub state: String,
}

/// A milestone as an issue or a pull request names it: its number in the repo and its title.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MilestoneRef {
    pub number: i64,
    pub title: String,
}

/// Who answers for an issue, or does it (`WorkItem.assignee`, `.delegate`): a person by their
/// owner name, a bot by its id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkPerson {
    pub kind: &'static str,
    pub id: String,
    /// What follows the @: a person's name, a bot's handle (`owner/handle` from another owner).
    pub name: String,
    pub display_name: String,
}

/// Where a change or work item came from: a merge request or an issue on the repo's host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Origin {
    pub host: code_forge::HostKind,
    pub number: u64,
    pub url: Option<String>,
    /// A change's: the account on the host that opened its merge request, as the host shows it
    /// to people (never roll's own account there). It's a name on that host, not a roll user's,
    /// and vouches for nothing in roll. `None` until the host names them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

impl Origin {
    /// A work item's `source` (`gitlab#12`) and URL.
    pub fn of_source(source: &str, url: Option<String>) -> Option<Origin> {
        let (host, number) = source.split_once('#')?;
        Some(Origin { host: code_forge::HostKind::parse(host)?, number: number.parse().ok()?, url, author: None })
    }
}

/// One entry of a repo's event feed (`/events`).
#[derive(Clone, Debug)]
pub struct Event {
    pub repo_id: String,
    /// `change`, `work`, `check`, `preview`, `queue`, `review` or `thread` (landings come
    /// from the store).
    pub kind: &'static str,
    pub data: Value,
}
