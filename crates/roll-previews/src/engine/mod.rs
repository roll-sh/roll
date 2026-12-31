//! The reconciler (docs/previews.md, "Converging"): every pass discovers which previews should
//! exist from roll code's open changes, then converges each unsettled preview to its desired
//! state. Every step looks before it makes, so a pass after a crash carries on where the last
//! one stopped.

use crate::ports::{Apps, Brancher, ChangeInfo, EnvSource, Secrets, ServiceSpec, Source, Target};
use crate::settings::{Settings, is_production};
use crate::store::{New, ResourceRow, Row, Store};
use crate::{Desired, Error, Kind, Mode, Preview, ResourceState, Result, ServiceState, State, branch_name};
use async_trait::async_trait;
use parking_lot::Mutex;
use roll_workspace::Workspace;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tracing::{info, warn};

/// A preview's lease in a cluster: its holder converges it, runs its services and serves its
/// hosts, so previews spread over the nodes. Discovering previews is the singleton's
/// (`Cluster::singleton("previews")`).
pub fn preview_key(id: &str) -> String {
    format!("preview:{id}")
}

/// Settled previews aren't converged again until something changes.
/// The most refused hosts a preview's activity names (the rest are counted).
const EGRESS_TOLD_MAX: usize = 50;
pub(crate) const SETTLED: i64 = i64::MAX;
/// How long a converge holds a preview (its `next_at` meanwhile); a crash is retried after it.
pub(crate) const CONVERGE_LEASE_MS: i64 = 300_000;
/// The first retry after a failed step, doubling up to [`MAX_BACKOFF_MS`].
const BACKOFF_MS: i64 = 15_000;
const MAX_BACKOFF_MS: i64 = 600_000;
/// How soon a preview whose project's rules couldn't be read reads them again: a server of the
/// version that wrote them is minutes away in a release.
const RULES_UNREAD_AGAIN_MS: i64 = 60_000;
/// A preview unused this long has its branches told it's idle ([`Brancher::idle`]).
pub const IDLE_AFTER_MS: i64 = 3_600_000;

/// How long before an unused preview goes it says so: a day, or a quarter of a shorter TTL.
const WARN_BEFORE_MS: i64 = 86_400_000;

/// The runtime fact a page said for a change leaves until its next screenshot run: that run is
/// due at the head it has (`Engine::set_page`, `Engine::shot_due`).
pub(crate) const PAGE_RETAKE: &str = "page_retake";

/// When a preview goes, and how long before that it says so: unused since `last_active_at` for
/// `ttl_hours`, or at `expires_at`, whichever is first, and never before its keep.
pub(crate) fn goes(last_active_at: i64, expires_at: Option<i64>, kept_until: Option<i64>, ttl_hours: u32) -> (i64, i64) {
    let ttl_ms = ttl_hours as i64 * 3_600_000;
    // It goes once it's past both its keep and its first deadline (the TTL, or a fixed expiry).
    let deadline = expires_at.map_or(last_active_at + ttl_ms, |e| e.min(last_active_at + ttl_ms));
    (kept_until.map_or(deadline, |k| k.max(deadline)), WARN_BEFORE_MS.min(ttl_ms / 4))
}

/// When a preview goes, if that's within its warning: unused since `last_active_at` for
/// `ttl_hours`, or at `expires_at`, whichever is first. `None` when it's kept or not close.
pub fn goes_soon(last_active_at: i64, expires_at: Option<i64>, kept_until: Option<i64>, ttl_hours: u32, now: i64) -> Option<i64> {
    let (at, warning) = goes(last_active_at, expires_at, kept_until, ttl_hours);
    (at - now <= warning).then_some(at)
}

/// When a preview that isn't going yet is next due for its project's discovery, whatever is heard
/// of it meanwhile (its row's `discover_at`): when its warning starts, and once warned, when it
/// goes. Used meanwhile, it's due early and told later then; never late.
pub fn discover_at(last_active_at: i64, expires_at: Option<i64>, kept_until: Option<i64>, ttl_hours: u32, now: i64) -> i64 {
    let (at, warning) = goes(last_active_at, expires_at, kept_until, ttl_hours);
    if at - now <= warning { at } else { at - warning }
}

/// Whether using a preview would push back when it goes (`at`): not when that's its keep or a
/// fixed expiry (a branch preview's).
pub fn use_extends(last_active_at: i64, expires_at: Option<i64>, ttl_hours: u32, at: i64) -> bool {
    at == last_active_at + ttl_hours as i64 * 3_600_000 && expires_at.is_none_or(|e| e > at)
}

/// A duration as the activity says it: `23 hours`, `40 minutes`.
fn in_words(ms: i64) -> String {
    let m = (ms.max(0) + 59_999) / 60_000;
    match m {
        0..=1 => "a minute".into(),
        2..=119 => format!("{m} minutes"),
        _ => format!("{} hours", (m + 30) / 60),
    }
}

/// Previews converged at once.
const PARALLEL: usize = 4;

/// What a pass does besides converging the previews that are due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// Everything: every project discovered, and the housekeeping ([`Engine::pass`]).
    Whole,
    /// The loop's own, each [`Config::interval`]: the projects something named or whose
    /// previews' time has come, the sweep when it's due, and the housekeeping.
    Timer,
    /// One an event or a request woke: the projects something named, the sweep when it's due.
    Woken,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Services answer on `<label>.<domain>`.
    pub domain: String,
    pub scheme: String,
    pub port: Option<u16>,
    /// A pass at least this often: the previews that are due, the projects something asked
    /// about or whose previews' time has come (a TTL's warning, its end), and this node's
    /// housekeeping (leases, drains, refused egress), each read by what's due or runs here.
    pub interval: Duration,
    /// How often the discovering node looks at every project whatever was heard of it (the
    /// sweep): what no event, request, converge or due time says (a branch a mirror moved without
    /// a change on it, a repo whose owner changed in roll code, the reset and usage schedules)
    /// waits this long at most. The safety net under everything a pass is told.
    pub discover_every: Duration,
    /// How often branches' sizes and costs are read again.
    pub usage_every: Duration,
    /// How often a settled sleeping preview goes through a whole converge (its secrets
    /// environment's 24 h lease renewed, its base's links followed, its data checked); in between,
    /// only its usage is read, every `usage_every`.
    pub settled_every: Duration,
    /// Where services reach roll's mail catcher (`host:port` as a client on this node writes it;
    /// containers get it rewritten). `None`: no catcher, and previews' mail fails.
    pub mail: Option<String>,
    /// Where services reach rolld's API for their OpenTelemetry intake (`host:port` as a client on
    /// this node writes it; containers get it rewritten). `None`: no traces.
    pub otlp: Option<String>,
    /// How often the holder compares its previews with main's: routes from their traces, and
    /// errors from their output (a read of their logs).
    pub routes_every: Duration,
    pub new_errors_every: Duration,
    /// How long a masked base serves new branches before the next one is made from the parent as
    /// it is then (`ROLL_PREVIEWS_MASK_BASE_HOURS`; zero: every masked branch masks its own copy).
    pub mask_base_for: Duration,
    /// Where a person reaches rolld's API from their mail program (its public URL): the one-click
    /// unsubscribe link in the mail about notes. `None`: mail goes without one.
    pub api_url: Option<String>,
    /// roll's dashboard (`https://roll.example`): a kept session's link opens its player there.
    /// `None`: the link is the dashboard's path alone.
    pub web_url: Option<String>,
    /// How many screenshot runs go at once beside previews (`None`: `ROLL_PREVIEWS_SCREENSHOT_SLOTS`,
    /// else by this node's cores), and how many where the browser is a task of its own (`None`:
    /// `ROLL_PREVIEWS_BROWSER_TASKS`, else 4).
    pub screenshot_slots: Option<usize>,
    pub browser_tasks: Option<usize>,
    /// How many flows' runs go at once, every preview's (`None`: `ROLL_PREVIEWS_FLOW_SLOTS`, else
    /// by this node's cores).
    pub flow_slots: Option<usize>,
    /// What uploads (files for a service) take of this node at once, roll apps' too, and where they are until a service has them.
    pub uploads: roll_uploads::Room,
    pub files: std::path::PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            domain: "preview.localhost".into(),
            scheme: "http".into(),
            port: None,
            interval: Duration::from_secs(15),
            discover_every: Duration::from_secs(60),
            usage_every: Duration::from_secs(300),
            settled_every: Duration::from_secs(3600),
            mail: None,
            otlp: None,
            routes_every: Duration::from_secs(60),
            new_errors_every: Duration::from_secs(300),
            mask_base_for: Duration::from_secs(24 * 3600),
            api_url: None,
            web_url: None,
            screenshot_slots: None,
            browser_tasks: None,
            flow_slots: None,
            uploads: roll_uploads::Room::new(512 << 20),
            files: std::env::temp_dir().join("roll-previews-files"),
        }
    }
}

impl Config {
    /// A host label's URL under a project's own preview domain (`(base, https)`), or under rolld's.
    pub fn url_in(&self, domain: Option<&(String, bool)>, host: &str) -> String {
        match domain {
            Some((base, https)) => format!("{}://{host}.{base}", if *https { "https" } else { "http" }),
            None => self.url(host),
        }
    }

    pub fn url(&self, host: &str) -> String {
        let port = match (self.scheme.as_str(), self.port) {
            ("http", Some(80)) | ("https", Some(443)) | (_, None) => String::new(),
            (_, Some(p)) => format!(":{p}"),
        };
        format!("{}://{host}.{}{port}", self.scheme, self.domain)
    }
}

/// What an engine did since it started: converges and screenshots, and how many failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub converges: u64,
    pub converge_failures: u64,
    pub screenshots: u64,
    pub screenshot_failures: u64,
}

#[derive(Default)]
pub(crate) struct Counters {
    converges: std::sync::atomic::AtomicU64,
    converge_failures: std::sync::atomic::AtomicU64,
    screenshots: std::sync::atomic::AtomicU64,
    screenshot_failures: std::sync::atomic::AtomicU64,
}

impl Counters {
    pub(crate) fn add(c: &std::sync::atomic::AtomicU64) {
        c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A preview's errors by `(id, minutes)`: when read (ms), and what (masked).
type ErrorsRead = HashMap<(String, i64), (i64, Vec<crate::ErrorGroup>)>;
/// How many errors a preview's services wrote by `(id, minutes)`: when read (ms), and how many.
type ErrorCountsRead = HashMap<(String, i64), (i64, u64)>;

/// Tokens of roll's issuer answered in the last minute: (preview, service, audience) → (when, token).
/// Agents' runs' pictures, by run: (preview, when, PNG).
type TriedPictures = HashMap<String, (String, i64, Vec<u8>)>;
type OidcIssued = HashMap<(String, String, String), (i64, crate::OidcToken)>;

/// How long nothing asks for a lease here before it's looked at whether its preview is gone, and how often that is
/// ([`Engine::give_back_gone`]).
const GONE_IDLE: Duration = Duration::from_secs(120);
const GONE_EVERY: Duration = Duration::from_secs(60);
/// How many go back at a time.
const GONE_AT_ONCE: usize = 200;

/// How often the leader looks for masked bases to delete.
const BASES_SWEPT_EVERY: Duration = Duration::from_secs(600);

/// How often the leader takes a few pages of the reseal after a deployment-key rotation
/// (`store/reseal.rs`), and how many.
const RESEAL_EVERY: Duration = Duration::from_secs(60);
const RESEAL_PAGES: usize = 8;

/// One run at a time of something the leader starts each tick and doesn't wait for: a tick that
/// finds the last run going skips its own.
#[derive(Default)]
struct OneRun(Arc<std::sync::atomic::AtomicBool>);

/// Held by a run of a [`OneRun`]: dropped (also on a panic), the next tick may start one.
struct Running(Arc<std::sync::atomic::AtomicBool>);

impl OneRun {
    fn start(&self) -> Option<Running> {
        (!self.0.swap(true, std::sync::atomic::Ordering::AcqRel)).then(|| Running(self.0.clone()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Code running on a copy of a preview's data on roll's runtime: main's on a change's
/// (main_on_change.rs), or the preview's own for replayed writes (replay.rs): its revision, and
/// the copy's variables.
type MainRun = (String, Vec<(String, String)>);

/// The repos and the `required` rules last told roll code for a project.
type HoldsTold = (Vec<String>, Vec<String>);

/// Whether the project's filters leave each open change out, as last told roll code, by (project,
/// change): the head and why, or nothing.
type LeftOutTold = HashMap<(String, String), Option<(String, String)>>;

pub struct Engine {
    pub cfg: Config,
    pub store: Arc<Store>,
    workspace: Arc<Workspace>,
    source: Arc<dyn Source>,
    branchers: HashMap<Kind, Arc<dyn Brancher>>,
    apps: Arc<dyn Apps>,
    secrets: Arc<dyn Secrets>,
    /// Whether this node runs the reconciler (`singleton("previews")` in a cluster).
    leader: Box<dyn Fn() -> bool + Send + Sync>,
    kick: Notify,
    /// In a cluster: requests that act on running services go to the reconciler's node.
    pub cluster: std::sync::OnceLock<Arc<roll_cluster::Cluster>>,
    /// Who may open a project's previews under team access; unset, nobody signs in.
    pub visitors: std::sync::OnceLock<Arc<dyn crate::ports::Visitors>>,

    /// Where a Git URL service's previews are posted (rolld: roll apps' GitHub App connection).
    pub git_report: std::sync::OnceLock<Arc<dyn crate::ports::GitReport>>,
    /// The projects' log drains (roll apps'); unset, previews' runtime output goes to none.
    pub drains: std::sync::OnceLock<Arc<dyn crate::ports::Drains>>,
    /// roll's OIDC issuer for the preview's own services (`oidc_audiences`), when it's here.
    pub issuer: std::sync::OnceLock<Arc<dyn crate::ports::Issuer>>,
    /// Tokens issued in the last minute, by preview, service and audience (as roll apps' are).
    oidc_issued: Mutex<OidcIssued>,
    /// Forwarded connections open per preview, and when each (preview, person, service, port)
    /// was last said in the activity (`shell.rs`).
    forwards: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicUsize>>>,
    forwards_said: Mutex<HashMap<(String, String, String, u16), i64>>,
    /// What ends a preview's forwarded connections when it goes, by preview.
    forwards_end: Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>,
    /// Agents' runs going (`…/try`), by preview: at most [`shell::TRIES_AT_ONCE`] each.
    tries_going: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicUsize>>>,
    /// Their pictures, by run: (preview, when, PNG), for [`shell::TRY_KEPT_MS`].
    tries: Mutex<TriedPictures>,
    /// Services swapped for a laptop's process (`roll preview swap`): by preview and service, who.
    swaps: Mutex<HashMap<(String, String), String>>,
    /// Each preview's recent spans (`traces.rs`), and what reads an OTLP request into them
    /// (rolld: roll apps' reader); unset, the intake answers 404.
    traces: Mutex<traces::Kept>,
    /// When `tend_routes` last read the slower routes.
    routes_read: Mutex<Option<std::time::Instant>>,
    /// When `read_new_errors` last ran, and what each preview's new errors were then (no values
    /// are read again for the same).
    new_errors_read: Mutex<Option<std::time::Instant>>,
    new_errors_seen: Mutex<HashMap<String, Vec<String>>>,
    /// A round of `read_slower_routes` runs (off the pass), and each held preview's slower routes'
    /// names masked so far (raw → masked: its values aren't read again for the same).
    routes_running: std::sync::atomic::AtomicBool,
    routes_masked: Mutex<HashMap<String, HashMap<String, String>>>,
    pub span_reader: std::sync::OnceLock<Arc<dyn crate::ports::SpanReader>>,
    /// What shrinks a replay's photos past 1 MiB outside rolld (rolld: the runtime, in roll's
    /// browsers image); unset, such a photo isn't kept, saying so.
    pub shrinker: std::sync::OnceLock<Arc<dyn crate::ports::Shrinker>>,
    /// rolld's guarded client (`roll_net::PublicOnly`, no redirects, the literal-host check, a
    /// bounded read), for the URLs a page names on other sites: a replay's fonts from another
    /// site. Unset, those aren't kept.
    pub outside: std::sync::OnceLock<Arc<dyn roll_oidc::Fetch + Send + Sync>>,
    /// The node's shrinks of replays' photos at once ([`requests::SHRINKS_AT_ONCE`]: each is a
    /// sandbox of 1 GiB), held by a recording around reading its photos past 1 MiB again and their
    /// shrink, and its fetches of other sites' fonts at once ([`requests::OUTSIDE_AT_ONCE`]: each
    /// holds a blocking thread until rolld's client gives up); of each, a project holds at most
    /// [`requests::SHRINKS_A_PROJECT`] and [`requests::OUTSIDE_A_PROJECT`].
    shrinks: requests::Fair,
    outside_fetches: requests::Fair,
    /// What each replay's source came to in a preview, by (preview, source: a photo's SHA-256
    /// and the size asked, another site's font's URL): the digest of what was kept of it, or why
    /// nothing was. A source is shrunk or fetched once a preview (while what it made is kept), or
    /// again after a failure not of its bytes ([`requests::CameTo::Failed`]).
    kept_from: Mutex<HashMap<(String, String), requests::CameTo>>,
    /// The link variables each preview's service's flows' view last said it reaches none of.
    views_unreached: Mutex<HashMap<(String, String), Vec<String>>>,
    /// Who may name another environment's keys in the project's rules (rolld: roll secrets);
    /// unset, a rule's reference to one is refused.
    pub reveal: std::sync::OnceLock<Arc<dyn crate::ports::Reveal>>,
    /// Neon's API (rolld: Neon's own, or the operator's `ROLL_PREVIEWS_NEON_URL`), for projects
    /// whose rules take their database from Neon (`settings::Database`); unset, such a branch fails
    /// saying so.
    pub neon: std::sync::OnceLock<crate::neon::Api>,
    /// What rolld's gate would decide for a grant's own request to roll code (rolld: roll-access);
    /// unset, no grant writes roll code through previews.
    pub gate: std::sync::OnceLock<Arc<dyn crate::ports::Gate>>,
    /// Open shells in previews' services (`shell.rs`), by id.
    shells: Mutex<HashMap<String, Arc<shell::ShellSession>>>,
    /// Each running service's follower to the drains (`drains.rs`), by preview and service.
    draining: Mutex<HashMap<(String, String), Arc<drains::Draining>>>,
    /// The project of each preview with a service running here, read once when it's first seen
    /// running (`tend_drains`): a pass asks its drains without reading the preview again.
    drain_projects: Mutex<HashMap<String, String>>,
    /// When this process started, as Docker's `--since` takes it: a follower's first start.
    started_stamp: String,
    usage_read: Mutex<HashMap<String, i64>>,
    /// When each preview last went through a whole converge to its end (ms).
    converged_at: Mutex<HashMap<String, i64>>,
    /// What each preview's services used, read at (ms): `GET …/metrics` reads them again only after
    /// [`METRICS_FOR`], however many sheets poll.
    metrics_read: Mutex<HashMap<String, (i64, Vec<crate::ServiceMetrics>)>>,
    /// Each preview's errors over a span of minutes, read at (ms): `GET …/errors` reads them again
    /// only after [`requests::ERRORS_FOR`].
    errors_read: Mutex<ErrorsRead>,
    /// The same, counted only (a list's rows): nothing in them is masked, so no values are read.
    error_counts_read: Mutex<ErrorCountsRead>,
    /// Keys the fingerprints `GET …/errors` answers (random per process): one is a group's name on
    /// a sheet, never a hash of what the error said.
    errors_key: [u8; 32],
    /// Previews whose screenshot a converge asked for; taken after the pass (`pass`).
    shots_wanted: Mutex<std::collections::HashSet<String>>,
    /// Previews with a screenshot task queued or running, and whether it was asked again
    /// meanwhile: never a second one at once (its container's name is the service's, so two
    /// would refuse each other).
    shots_running: Mutex<HashMap<String, bool>>,
    /// Screenshots that failed once at a head (preview, head): tried again once, since the service
    /// may have been stopped or redeployed underneath, before the head is given up on.
    shots_failed: Mutex<std::collections::HashSet<(String, String)>>,
    /// What this node did, for rolld's metrics (`Engine::stats`).
    counters: Counters,
    /// The hosts each preview's egress proxy refused that its activity already says.
    egress_told: Mutex<HashMap<String, std::collections::HashSet<String>>>,
    /// Held while a Git URL preview's report is posted: a converge's and a screenshot's at once
    /// would each make the pull request's first comment before either kept its id.
    git_reporting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Held while a spent budget puts a preview to sleep, and while a wake wakes it (`budget.rs`).
    budget_turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// What each preview's output mustn't show (`masks.rs`).
    log_masks: Mutex<HashMap<String, masks::Masks>>,
    /// The jobs running on this node, by preview and job, followed and kept (`kept.rs`).
    jobs_live: Mutex<HashMap<(String, String), Arc<kept::LiveJob>>>,
    /// Screenshots taken at once on this node ([`screenshot_slots`]).
    shooting: Arc<tokio::sync::Semaphore>,
    /// Screenshot runs where the browser is a task of its own (the fleet): a pool of their own,
    /// and one run a project at a time ([`Engine::screenshot_once`]).
    browsing: Arc<tokio::sync::Semaphore>,
    browsing_projects: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Flows' runs on this node at once, every preview's ([`flow_slots`]).
    flowing: Arc<tokio::sync::Semaphore>,
    /// Services a converge just deployed at a change's new head, woken after the pass (`warm`).
    warm_wanted: Mutex<Vec<(String, String)>>,
    /// When a service's deploy was first found still going (`StillDeploying`): one that never
    /// finishes fails after [`DEPLOY_WAIT_MS`].
    deploying_since: Mutex<HashMap<(String, String), i64>>,
    /// The unresolved secrets last told per preview (each set once in its activity).
    secrets_told: Mutex<HashMap<String, Vec<String>>>,
    /// The `required` rules last told roll code per open change, by project
    /// ([`Source::hold`](crate::ports::Source::hold)).
    holds_told: Mutex<HashMap<String, HoldsTold>>,
    /// What was last told roll code of each open change the project's own filters leave out, by
    /// (project, change): the head and why, or nothing ([`Source::left_out`](crate::ports::Source::left_out)).
    left_out_told: Mutex<LeftOutTold>,
    /// The rules' references last left out per preview, their writers unable to now (told once).
    refs_told: Mutex<HashMap<String, Vec<String>>>,
    /// Code run on roll's runtime on a copy of a preview's data, by (preview, service as it runs:
    /// `web@main`, `web@replay`): its revision and the copy's variables, only while it runs (held
    /// in memory: they're credentials).
    main_runs: Mutex<HashMap<(String, String), MainRun>>,
    /// Keys bound to hosts its egress doesn't allow, last told per preview.
    bound_told: Mutex<HashMap<String, Vec<String>>>,
    /// What ends a preview's interception when it's torn down (rolld, over roll secrets).
    pub intercepts: std::sync::OnceLock<Arc<dyn crate::ports::Intercepts>>,
    /// When each project's own preview domain was last read from roll apps (ms).
    domain_read: Mutex<HashMap<String, i64>>,
    /// The paths a head changes (`repo`, `head`, or `from..head`), for the path filters. Between
    /// two changesets they never change; since the merge base they could, if part of the change
    /// lands first, and then the next push reads them again. Cleared past [`PATHS_KEPT`] heads.
    paths_seen: Mutex<HashMap<(String, String), HeadPaths>>,
    /// One pass at a time.
    passing: tokio::sync::Mutex<()>,
    /// The projects to discover on the next pass ([`Engine::want`]): a repo of theirs changed,
    /// something was asked of them, or one of their previews was just converged.
    discover_wanted: Mutex<std::collections::HashSet<String>>,
    /// When every project was last discovered (every [`Config::discover_every`]).
    swept: Mutex<Option<std::time::Instant>>,
    /// When this node last gave the leases of previews that are gone back (every [`GONE_EVERY`]).
    gone_looked: Mutex<Option<std::time::Instant>>,
    /// When old masked bases were last looked for (every [`BASES_SWEPT_EVERY`]).
    bases_swept: parking_lot::Mutex<Option<std::time::Instant>>,
    /// When the reseal after a deployment-key rotation last took its pages (every
    /// [`RESEAL_EVERY`]).
    resealed: parking_lot::Mutex<Option<std::time::Instant>>,
    /// The reseal's pages running (a slow minute's must not overlap the next).
    resealing: OneRun,
    /// When every unresolved note's work item was last read (every
    /// [`requests::FIXED_NOTES_SWEPT_EVERY`]).
    fixed_notes_swept: parking_lot::Mutex<Option<std::time::Instant>>,
}

/// The variables a branch of `kind` is reached by (the first of a kind takes the plain names).
fn suffixed(vars: Vec<(String, String)>, suffix: Option<&str>) -> Vec<(String, String)> {
    match suffix {
        None => vars,
        Some(s) => vars.into_iter().map(|(k, v)| (format!("{k}_{s}"), v)).collect(),
    }
}

fn set(env: &mut Vec<(String, String)>, k: &str, v: String) {
    env.retain(|(name, _)| name != k);
    env.push((k.to_string(), v));
}

fn env_suffix(parent: &str) -> String {
    let s: String = parent.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    s.trim_matches('_').to_string()
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        store: Arc<Store>,
        workspace: Arc<Workspace>,
        source: Arc<dyn Source>,
        branchers: Vec<Arc<dyn Brancher>>,
        apps: Arc<dyn Apps>,
        secrets: Arc<dyn Secrets>,
        leader: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<Engine> {
        let (shooting, browsing) = (cfg.screenshot_slots.unwrap_or_else(screenshot_slots), cfg.browser_tasks.unwrap_or_else(browser_task_slots));
        let flowing = cfg.flow_slots.unwrap_or_else(flow_slots);
        let engine = Arc::new_cyclic(|me: &std::sync::Weak<Engine>| Engine {
            cfg,
            store,
            workspace,
            source,
            // An outside provider's branches are the engine's own: their key is read per preview.
            branchers: branchers.into_iter().chain([Arc::new(crate::neon::Branches::new(me.clone())) as Arc<dyn Brancher>]).map(|b| (b.kind(), b)).collect(),
            apps,
            secrets,
            leader,
            kick: Notify::new(),
            cluster: std::sync::OnceLock::new(),
            visitors: std::sync::OnceLock::new(),

            git_report: std::sync::OnceLock::new(),
            usage_read: Mutex::new(HashMap::new()),
            converged_at: Mutex::new(HashMap::new()),
            metrics_read: Mutex::new(HashMap::new()),
            errors_read: Mutex::new(HashMap::new()),
            error_counts_read: Mutex::new(HashMap::new()),
            errors_key: {
                let mut k = [0u8; 32];
                roll_crypto::random(&mut k);
                k
            },
            secrets_told: Mutex::new(HashMap::new()),
            holds_told: Mutex::new(HashMap::new()),
            left_out_told: Mutex::new(HashMap::new()),
            refs_told: Mutex::new(HashMap::new()),
            main_runs: Mutex::new(HashMap::new()),
            bound_told: Mutex::new(HashMap::new()),
            intercepts: std::sync::OnceLock::new(),
            domain_read: Mutex::new(HashMap::new()),
            paths_seen: Mutex::new(HashMap::new()),
            shots_wanted: Mutex::new(std::collections::HashSet::new()),
            shots_running: Mutex::new(HashMap::new()),
            shots_failed: Mutex::new(std::collections::HashSet::new()),
            counters: Counters::default(),
            shooting: Arc::new(tokio::sync::Semaphore::new(shooting.max(1))),
            browsing: Arc::new(tokio::sync::Semaphore::new(browsing.max(1))),
            browsing_projects: Mutex::new(HashMap::new()),
            flowing: Arc::new(tokio::sync::Semaphore::new(flowing.max(1))),
            egress_told: Mutex::new(HashMap::new()),
            git_reporting: Mutex::new(HashMap::new()),
            budget_turns: Mutex::new(HashMap::new()),
            log_masks: Mutex::new(HashMap::new()),
            jobs_live: Mutex::new(HashMap::new()),
            warm_wanted: Mutex::new(Vec::new()),
            deploying_since: Mutex::new(HashMap::new()),
            passing: tokio::sync::Mutex::new(()),
            discover_wanted: Mutex::new(std::collections::HashSet::new()),
            swept: Mutex::new(None),
            gone_looked: Mutex::new(None),
            bases_swept: parking_lot::Mutex::new(None),
            resealed: parking_lot::Mutex::new(None),
            resealing: OneRun::default(),
            fixed_notes_swept: parking_lot::Mutex::new(None),
            drains: std::sync::OnceLock::new(),
            issuer: std::sync::OnceLock::new(),
            oidc_issued: Mutex::new(HashMap::new()),
            draining: Mutex::new(HashMap::new()),
            drain_projects: Mutex::new(HashMap::new()),
            shells: Mutex::new(HashMap::new()),
            traces: Mutex::new(HashMap::new()),
            routes_read: Mutex::new(None),
            new_errors_read: Mutex::new(None),
            new_errors_seen: Mutex::new(HashMap::new()),
            routes_running: std::sync::atomic::AtomicBool::new(false),
            routes_masked: Mutex::new(HashMap::new()),
            span_reader: std::sync::OnceLock::new(),
            shrinker: std::sync::OnceLock::new(),
            outside: std::sync::OnceLock::new(),
            shrinks: requests::Fair::new(requests::SHRINKS_AT_ONCE, requests::SHRINKS_A_PROJECT),
            outside_fetches: requests::Fair::new(requests::OUTSIDE_AT_ONCE, requests::OUTSIDE_A_PROJECT),
            kept_from: Mutex::new(HashMap::new()),
            views_unreached: Mutex::new(HashMap::new()),
            reveal: std::sync::OnceLock::new(),
            neon: std::sync::OnceLock::new(),
            gate: std::sync::OnceLock::new(),
            forwards: Mutex::new(HashMap::new()),
            forwards_said: Mutex::new(HashMap::new()),
            forwards_end: Mutex::new(HashMap::new()),
            swaps: Mutex::new(HashMap::new()),
            tries_going: Mutex::new(HashMap::new()),
            tries: Mutex::new(HashMap::new()),
            started_stamp: drains::now_stamp(),
        });
        engine.hear_workspace();
        engine
    }

    /// What the workspace says changed is discovered on the next pass, not the sweep: a resource
    /// put on a project's canvas, taken off it or moved to another (a repo's previews made, or
    /// gone with its secrets and data), a project deleted, and what moves a project's trust in a
    /// resource (its members and their roles, a resource given a home in it). Heard on whichever
    /// node made the change, and handed to the discovering one as everything wanted is. What the
    /// workspace doesn't say (a repo's owner changed in roll code, a home moved away) is the
    /// sweep's.
    fn hear_workspace(self: &Arc<Self>) {
        let this = Arc::downgrade(self);
        let wanted = move |project: &str| {
            if let Some(e) = this.upgrade() {
                e.kick_project(project);
            }
        };
        let canvas = wanted.clone();
        self.workspace.on_canvas(Box::new(move |project| canvas(project)));
        let deleted = wanted.clone();
        self.workspace.on_delete(Box::new(move |d| deleted(&d.project.id)));
        let homed = wanted.clone();
        self.workspace.on_homed(Box::new(move |_, _, project, _| homed(project)));
        // A server-wide group's event names no project: the `group.lost` made from it does.
        self.workspace.on_event(Box::new(move |e| {
            if !e.project.is_empty() {
                wanted(&e.project);
            }
            Ok(())
        }));
    }

    /// Run passes until the engine is dropped: a timer pass every `interval`, and a pass as soon
    /// as something is asked of it or roll code nudges (however many nudges came meanwhile, one).
    pub fn start(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let this = Arc::downgrade(self);
        let mut nudges = self.source.nudges();
        tokio::spawn(async move {
            let mut timer = tokio::time::Instant::now();
            loop {
                let Some(e) = this.upgrade() else { return };
                // Every node converges the previews it holds; the leader also discovers.
                let pass = if tokio::time::Instant::now() >= timer { Pass::Timer } else { Pass::Woken };
                if let Err(err) = e.run(pass).await {
                    warn!(error = %err, "previews: a pass failed");
                }
                // The next timer pass an interval after this one ends, however long it took; a
                // woken pass doesn't put it off.
                if pass == Pass::Timer {
                    timer = tokio::time::Instant::now() + e.cfg.interval;
                }
                let kicked = async {
                    match nudges.as_mut() {
                        Some(n) => {
                            let _ = n.recv().await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    _ = e.kick.notified() => {}
                    _ = kicked => {}
                    _ = tokio::time::sleep_until(timer) => {}
                }
                // A burst of events is one pass: what each named is kept until the pass asks
                // ([`Source::repos_changed`]), and one that comes after this wakes the next.
                if let Some(n) = nudges.as_mut() {
                    while matches!(n.try_recv(), Ok(()) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))) {}
                }
                drop(e);
            }
        })
    }

    /// What this node's engine did since it started (rolld publishes the change each minute).
    pub fn stats(&self) -> Stats {
        let get = |c: &std::sync::atomic::AtomicU64| c.load(std::sync::atomic::Ordering::Relaxed);
        let c = &self.counters;
        Stats { converges: get(&c.converges), converge_failures: get(&c.converge_failures), screenshots: get(&c.screenshots), screenshot_failures: get(&c.screenshot_failures) }
    }

    /// Pass soon: the previews that are due converge.
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    /// Discover `project` on the next pass (its changes, branches, slots, TTLs), whichever node
    /// discovers: a pass that hears nothing of a project leaves it to the sweep.
    pub fn want(&self, project: &str) {
        self.discover_wanted.lock().insert(project.to_string());
    }

    /// Something was asked of `project`: discover it and converge what's due, soon.
    pub fn kick_project(&self, project: &str) {
        self.want(project);
        self.kick();
    }

    /// A service of `id` came up: a preview waiting on it (a health check asked while it was still
    /// starting, then left for [`DEPLOY_POLL_MS`]) converges now instead. Only a preview on its way
    /// up, never a settled one (a visit waking a service converges nothing). Safe beside a converge
    /// in flight: passes don't overlap, and that converge's own settling wins.
    pub fn service_up(&self, id: &str) {
        let Ok(now) = self.store.now_ms() else { return };
        let pulled = self.store.update(id, |row| {
            if matches!(row.state, State::Creating | State::Updating) && row.next_at > now && row.next_at != SETTLED {
                row.next_at = now;
            }
        });
        if pulled.is_ok_and(|row| row.next_at == now) {
            self.kick();
        }
    }

    /// Every project with previews on is discovered, and the previews of those with previews
    /// off go. One whose rules can't be read is neither ([`Engine::discover_unread`]).
    async fn sweep(&self) -> Result<()> {
        let started = std::time::Instant::now();
        let crate::store::EnabledProjects { enabled, unread } = self.store.enabled_projects()?;
        *self.swept.lock() = Some(started);
        // The safety net under `egress_watch`: rules a node on a version before it stored.
        match self.store.rederive_egress_watch() {
            Ok(0) => {}
            Ok(n) => info!(projects = n, "previews: which projects' egress is watched was derived again from their rules"),
            Err(e) => warn!(error = %e, "previews: deriving which projects' egress is watched"),
        }
        self.discover_wanted.lock().remove(crate::store::DISCOVER_ALL);
        for (project, settings) in &enabled {
            if let Err(e) = self.discover(project, settings).await {
                warn!(%project, error = %e, "previews: discovering");
                self.want(project);
            }
        }
        for project in &unread {
            if let Err(e) = self.discover_unread(project).await {
                warn!(%project, error = %e, "previews: following a project whose rules can't be read");
                self.want(project);
            }
        }
        // Rules that hold changes for a project whose previews are off, or that's gone (told by
        // this node or another, before a restart or the lease moving): let go. Never of one
        // whose rules can't be read.
        match self.source.held_projects().await {
            Ok(held) => {
                for project in held.iter().filter(|p| !unread.contains(p) && !enabled.iter().any(|(e, _)| e == *p)) {
                    // roll code still has them, whatever this node last told.
                    self.holds_told.lock().remove(project);
                    self.tell_holds(project, &[], None).await;
                }
            }
            Err(e) => warn!(error = %e, "previews: reading which projects' rules hold changes"),
        }
        let off = self.store.disabled_projects()?;
        if off.is_empty() {
            return Ok(());
        }
        for r in self.store.rows(None)? {
            if r.desired == Desired::Active && off.contains(&r.project_id) {
                self.mark_deleted(&r.id, "previews were turned off for the project")?;
            }
        }
        Ok(())
    }

    /// One pass: discover, then converge every preview that's due.
    /// Whether a screenshot run is queued or running for any preview: one asked for while
    /// another runs goes again after it, so a caller that writes screenshots itself (a test)
    /// waits this out first.
    pub fn shooting(&self) -> bool {
        !self.shots_running.lock().is_empty()
    }

    /// A whole pass: every project is discovered (the sweep) and this node's housekeeping runs,
    /// whatever was heard and whenever they last did.
    pub async fn pass(self: &Arc<Self>) -> Result<()> {
        self.run(Pass::Whole).await
    }

    /// The pass an event or a request wakes. It discovers only the projects something named (a
    /// roll code event's repo, a request, a converge: [`Engine::want`]) and converges only the
    /// previews that are due, read by `next_at`'s index: what it costs follows what changed, not
    /// how many previews there are. Every project is still discovered each
    /// [`Config::discover_every`] (and when roll code's feed lagged), and the engine's own loop
    /// also makes a timer pass each [`Config::interval`], with this node's housekeeping.
    pub async fn tick(self: &Arc<Self>) -> Result<()> {
        self.run(Pass::Woken).await
    }

    /// Discover one project something named: its previews under its rules, or, with previews
    /// turned off, its previews gone (never for rules that can't be read).
    async fn discover_named(&self, project: &str) -> anyhow::Result<()> {
        let stored = match self.store.stored_settings(project) {
            Err(Error::RulesUnread { .. }) => return self.discover_unread(project).await,
            read => read?,
        };
        match stored {
            Some(s) if s.enabled => self.discover(project, &s).await?,
            Some(_) => {
                // Its rules hold nothing any more, before its previews go.
                self.tell_holds(project, &[], None).await;
                for r in self.store.rows(Some(project))?.into_iter().filter(|r| r.desired == Desired::Active) {
                    self.mark_deleted(&r.id, "previews were turned off for the project")?;
                }
            }
            None => {}
        }
        Ok(())
    }

    /// The projects to discover on this pass, or `None` for all of them (the sweep). On a node
    /// that doesn't discover, what it heard is handed to the one that does through the database
    /// ([`Engine::hand_over`]), and nothing is discovered here.
    fn to_discover(&self, pass: Pass) -> Result<Option<Vec<String>>> {
        // The repos roll code's events named since the last pass: their projects are wanted.
        let changed = self.source.repos_changed();
        let mut unheard = changed.missed;
        // Who pushed which branch: whom a new note on its preview tells (best effort).
        if let Err(e) = self.store.note_pushes(&changed.pushes) {
            warn!(error = %e, "previews: keeping who pushed a branch");
        }
        // A repo is on its canvases by the name it was put there by: its case, or a name it was
        // renamed away from.
        let names: Vec<String> = changed.repos.iter().chain(&changed.old_names).cloned().collect();
        let refs = match self.canvas_repos(&names) {
            Ok(refs) => refs,
            Err(e) => {
                warn!(error = %e, "previews: reading the canvases a repo is on");
                unheard = true;
                Vec::new()
            }
        };
        for repo in &refs {
            match self.workspace.projects_of(roll_workspace::Kind::Repo.as_str(), repo) {
                Ok(projects) => self.discover_wanted.lock().extend(projects),
                Err(e) => {
                    warn!(%repo, error = %e, "previews: reading a repo's projects");
                    unheard = true;
                }
            }
        }
        // One that may have missed an event wants every project: kept with what's wanted, so a
        // read that fails below, or a node that doesn't discover, loses none of it.
        if unheard {
            self.want(crate::store::DISCOVER_ALL);
        }
        if !(self.leader)() {
            self.hand_over();
            return Ok(Some(Vec::new()));
        }
        // The projects with a preview whose time has come (its TTL's warning, or its end), by
        // their due times' index: on time, whatever the sweep's is. One still due after its
        // discovery failed is read again here on the next pass.
        let due = self.store.discover_due(self.store.now_ms()?)?;
        // What other nodes asked for, taken before anything is read: asked again meanwhile, it's
        // discovered again.
        let asked = self.store.take_discovery_wanted()?;
        let mut wanted: Vec<String> = std::mem::take(&mut *self.discover_wanted.lock()).into_iter().chain(asked).chain(due).collect();
        // Everything, when asked, when an event may have gone unheard, and every `discover_every`.
        let everything = pass == Pass::Whole || wanted.iter().any(|p| p == crate::store::DISCOVER_ALL) || self.swept.lock().is_none_or(|t| t.elapsed() >= self.cfg.discover_every);
        if everything {
            // Until the sweep has read the projects, it's still wanted ([`Engine::sweep`]).
            self.want(crate::store::DISCOVER_ALL);
            return Ok(None);
        }
        wanted.sort();
        wanted.dedup();
        Ok(Some(wanted))
    }

    /// The repos on a project's canvas by one of `names` (`owner/name`), by the name the canvas
    /// has: matched without case, as a repo's name is one whatever its case and roll code keeps a
    /// renamed repo's old names lowercase.
    pub fn canvas_repos(&self, names: &[String]) -> Result<Vec<String>> {
        Ok(self.workspace.refs_named(roll_workspace::Kind::Repo.as_str(), names)?)
    }

    /// On a node that doesn't discover: the projects wanted here are written for the node that
    /// does ([`Store::want_discovery`]), which takes them on its next pass. This node sweeps as
    /// soon as discovering becomes its job: what the last one still held in memory is gone.
    fn hand_over(&self) {
        *self.swept.lock() = None;
        // Whatever this node told may be another's word by the time it discovers again.
        self.holds_told.lock().clear();
        self.left_out_told.lock().clear();
        let wanted: Vec<String> = std::mem::take(&mut *self.discover_wanted.lock()).into_iter().collect();
        if !wanted.is_empty()
            && let Err(e) = self.store.want_discovery(&wanted)
        {
            warn!(error = %e, "previews: asking for projects to be discovered (tried again next pass)");
            self.discover_wanted.lock().extend(wanted);
        }
    }

    async fn run(self: &Arc<Self>, pass: Pass) -> Result<()> {
        let _one = self.passing.lock().await;
        match self.to_discover(pass)? {
            Some(wanted) => {
                for project in &wanted {
                    if let Err(e) = self.discover_named(project).await {
                        warn!(%project, error = %e, "previews: discovering");
                        self.want(project);
                    }
                }
            }
            // The sweep. One that fails before it has read the projects is made again next pass.
            None => self.sweep().await?,
        }
        if (self.leader)() {
            // Masked bases no longer branched from, once nothing comes from them.
            let sweep = { let mut at = self.bases_swept.lock(); let due = at.is_none_or(|t| t.elapsed() >= BASES_SWEPT_EVERY); if due { *at = Some(std::time::Instant::now()); } due };
            if sweep {
                // Seeded bases first: one is a branch of a masked base, which stays while it does.
                self.drop_old_seed_bases(None).await;
                for (kind, parent) in self.store.mask_base_parents()? {
                    if let Ok(b) = self.brancher(kind) {
                        let b = b.clone();
                        self.drop_old_mask_bases(&b, kind, &parent).await;
                    }
                }
            }
            // What only a rotation's previous key opens, sealed again with the current one.
            let reseal = { let mut at = self.resealed.lock(); let due = at.is_none_or(|t| t.elapsed() >= RESEAL_EVERY); if due { *at = Some(std::time::Instant::now()); } due };
            if reseal && let Some(running) = self.resealing.start() {
                let store = self.store.clone();
                tokio::task::spawn_blocking(move || {
                    let _running = running;
                    for _ in 0..RESEAL_PAGES {
                        match store.reseal_page() {
                            Ok(true) => {}
                            Ok(false) => return,
                            Err(e) => return warn!(error = %e, "previews: resealing under the current deployment key"),
                        }
                    }
                });
            }
        }
        let now = self.store.now_ms()?;
        let due = self.store.due_rows(now)?;
        let sem = Arc::new(tokio::sync::Semaphore::new(PARALLEL));
        let mut set = tokio::task::JoinSet::new();
        for r in due {
            // In a cluster, only the preview's holder converges it (and runs its services).
            let guard = match self.cluster.get() {
                Some(c) => match c.route_async(&preview_key(&r.id)).await {
                    Ok(roll_cluster::Route::Local(g)) => Some(g),
                    _ => continue,
                },
                None => None,
            };
            let this = self.clone();
            let permit = sem.clone().acquire_owned().await.map_err(|e| Error::Internal(e.to_string()))?;
            let cluster = self.cluster.get().cloned();
            set.spawn(async move {
                let (id, project) = (r.id.clone(), r.project_id.clone());
                // Cut short if this node loses the preview's lease meanwhile (a partition): the
                // new holder converges it, never both at once.
                match (&cluster, &guard) {
                    (Some(c), Some(g)) => {
                        let _ = c.while_guarded(g, this.converge_one(r)).await;
                    }
                    _ => this.converge_one(r).await,
                }
                // What a converge leaves is the project's next discovery's to read (a slot freed
                // for a waiting preview, a head up whose browser checks are due, a notice).
                this.want(&project);
                drop((permit, guard));
                id
            });
        }
        while set.join_next().await.is_some() {}
        // What those converges left for the discovering node, when that's another: told now,
        // not at this node's next pass.
        if !(self.leader)() {
            self.hand_over();
        }
        // What only time makes due on this node: on the timer, however many passes events and
        // requests wake in between. None of it reads every preview: the leases by their own
        // rows, the drains by what the runtime runs here, refused egress by the previews of the
        // projects whose rules list hosts.
        let timer = pass != Pass::Woken;
        if timer {
            self.tend_leases().await;
            self.tend_bypasses().await;
            self.tend_drains().await;
            let look = { let mut at = self.gone_looked.lock(); let due = at.is_none_or(|t| t.elapsed() >= GONE_EVERY); if due { *at = Some(std::time::Instant::now()); } due };
            if look {
                self.give_back_gone(GONE_IDLE).await;
            }
        }
        self.tend_tells().await;
        self.tend_fixed_notes().await;
        self.tend_routes();
        if timer {
            self.note_refused_egress().await;
            // Sessions kept without a note, past their project's days (a read never shows them).
            if let Err(e) = self.store.expire_sessions() {
                warn!(error = %e, "previews: deleting sessions past their days");
            }
        }
        // Services those converges deployed at a new head, woken so their first visit is warm (a
        // few at a time, off the pass).
        let warm: Vec<(String, String)> = std::mem::take(&mut *self.warm_wanted.lock());
        let waking = Arc::new(tokio::sync::Semaphore::new(4));
        for (id, svc) in warm {
            let (apps, gate, cluster) = (self.apps.clone(), waking.clone(), self.cluster.get().cloned());
            tokio::spawn(async move {
                let Ok(_one) = gate.acquire_owned().await else { return };
                // Only where the preview's services run (its lease's holder, which stops them
                // when the lease moves).
                let _guard = match &cluster {
                    Some(c) => match c.route_async(&preview_key(&id)).await {
                        Ok(roll_cluster::Route::Local(g)) => Some(g),
                        _ => return,
                    },
                    None => None,
                };
                if let Err(e) = apps.wake(&id, &svc).await {
                    warn!(preview = %id, service = %svc, error = %e, "previews: warming a service after a push");
                }
            });
        }
        // Screenshots asked for by those converges, one at a time, off the pass: a slow service
        // or a first pull of the browser image holds nothing else up.
        let wanted: Vec<String> = self.shots_wanted.lock().drain().collect();
        for id in wanted {
            // One task per preview at a time: an ask while one is queued or running marks it to
            // go again once it's done (at whatever head the preview is at then).
            {
                let mut running = self.shots_running.lock();
                if let Some(again) = running.get_mut(&id) {
                    *again = true;
                    continue;
                }
                running.insert(id.clone(), false);
            }
            let this = self.clone();
            tokio::spawn(async move {
                loop {
                    this.screenshot_once(&id).await;
                    let mut running = this.shots_running.lock();
                    match running.get_mut(&id) {
                        Some(again) if *again => *again = false,
                        _ => {
                            running.remove(&id);
                            break;
                        }
                    }
                }
            });
        }
        Ok(())
    }
}

impl Engine {
    /// Give the leases back that this node holds for previews that are gone, once nothing here used them for `idle`. A preview's
    /// lease goes with it, but a request that was on its way then takes it again, and it would stay for good. A preview that only
    /// sleeps keeps its own: what this node keeps of it (its builds, its latest requests) goes with the lease.
    #[doc(hidden)]
    pub async fn give_back_gone(&self, idle: Duration) {
        let Some(cluster) = self.cluster.get().cloned() else { return };
        let held: Vec<String> = cluster.idle(idle).iter().filter_map(|k| k.strip_prefix("preview:")).map(str::to_string).collect();
        let store = self.store.clone();
        let looked = tokio::task::spawn_blocking(move || {
            // (What can't be a preview's id isn't asked about: a database may refuse the whole question for it.)
            let (ids, others): (Vec<String>, Vec<String>) = held.into_iter().partition(|id| crate::api::check_id(id).is_ok());
            let there = store.exist(&ids)?;
            for id in ids.iter().filter(|id| !there.contains(*id)).take(GONE_AT_ONCE) {
                // (Read again once no request can come in between. One that can't be read keeps its lease.)
                cluster.release_if_idle(&preview_key(id), idle, || matches!(store.row(id), Err(Error::NotFound(_))));
            }
            for id in others.iter().take(GONE_AT_ONCE) {
                cluster.release_if_idle(&preview_key(id), idle, || true);
            }
            Ok::<_, Error>(())
        });
        if let Ok(Err(e)) = looked.await {
            warn!(error = %e, "previews: looking for leases of previews that are gone");
        }
    }

    /// One screenshot run of a preview, in a slot: if it's still wanted (ready, the rules still
    /// ask, not taken at this head meanwhile), then the change and its pull request told at once.
    ///
    /// Which slot depends on where the browser runs. Beside a preview (Docker) it's this node's
    /// CPUs and memory: one of the per-core slots. As a task of its own (the fleet) it's minutes
    /// of waiting on a task elsewhere, so it takes none of those: a small pool of its own, and
    /// one run a project at a time, waited for before the pool. A project whose page hangs holds
    /// one place of the pool, and no other project's required visual review waits behind it.
    async fn screenshot_once(&self, id: &str) {
        let Ok(r) = self.store.row(id) else { return };
        let apart = matches!(self.apps.can(&r.project_id).await, Ok(can) if can.browser && !can.browser_beside);
        let _held = if apart {
            let mine = {
                let mut projects = self.browsing_projects.lock();
                // Nobody runs or waits for these any more.
                projects.retain(|_, one| Arc::strong_count(one) > 1);
                projects.entry(r.project_id.clone()).or_default().clone()
            };
            let one = mine.lock_owned().await;
            let Ok(slot) = self.browsing.clone().acquire_owned().await else { return };
            (Some(one), slot)
        } else {
            let Ok(slot) = self.shooting.clone().acquire_owned().await else { return };
            (None, slot)
        };
        // As it is now, after the wait.
        let Ok(r) = self.store.row(id) else { return };
        let Ok(s) = self.store.settings(&r.project_id) else { return };
        if r.state != State::Ready || !s.checks.screenshot || !self.shot_due(&r).await {
            return;
        }
        if self.take_screenshot(&r).await
            && let Ok(row) = self.store.row(id)
        {
            self.report(row).await;
        }
    }

    /// Whether `c` gets a preview: [`wants`], then the path filters on what it touches (unless
    /// its title asked for one). Paths that can't be read count as a match: one change's diff
    /// never stops the project's other previews.
    pub(super) async fn wanted(&self, s: &Settings, c: &ChangeInfo) -> bool {
        if !wants(s, c) {
            return false;
        }
        if (s.paths.is_empty() && s.ignore_paths.is_empty()) || asks(c) == Some(true) {
            return true;
        }
        match self.paths_of(&c.repo, &c.head, None).await {
            Ok(paths) => paths.is_none_or(|p| touches(s, &p)),
            Err(e) => {
                warn!(change = %c.id, error = %e, "previews: reading a change's paths");
                true
            }
        }
    }

    /// Why the project's own filters leave `c` out, when nothing its author chose does (no
    /// `[skip preview]`, `[preview]` or label, a branch the rules take, not a draft they skip,
    /// previews not only on request): its host-checked author (`verified_author`, a GitHub pull
    /// request's login) in `skip_authors`, or nothing it changes since its merge base taken by
    /// `paths` and `ignore_paths`. `None` otherwise, or when what it changes can't be read. An
    /// author the change names itself (an API body's, a commit's) skips its preview but never
    /// frees it from the rules: any writer can name a bot.
    pub(super) async fn left_out_by(&self, s: &Settings, c: &ChangeInfo) -> Option<String> {
        if !c.open || asks(c).is_some() || s.manual || (c.draft && !s.drafts) || !crate::glob::any(&s.branches, c.branch.as_deref().unwrap_or("*")) {
            return None;
        }
        if let Some(a) = c.verified_author.as_deref().filter(|a| crate::glob::any(&s.skip_authors, a)) {
            return Some(format!("its author {a} is in the project's skip_authors"));
        }
        if s.paths.is_empty() && s.ignore_paths.is_empty() {
            return None;
        }
        match self.paths_of(&c.repo, &c.head, None).await {
            Ok(Some(p)) if !touches(s, &p) => Some("it changes only paths the project's paths and ignore_paths leave out".into()),
            _ => None,
        }
    }

    /// The paths `head` changes since its merge base, or (`from`) since changeset `from`, cached
    /// (see `paths_seen`).
    async fn paths_of(&self, repo: &str, head: &str, from: Option<&str>) -> anyhow::Result<HeadPaths> {
        let key = (repo.to_string(), match from {
            Some(f) => format!("{f}..{head}"),
            None => head.to_string(),
        });
        if let Some(p) = self.paths_seen.lock().get(&key).cloned() {
            return Ok(p);
        }
        let p = match from {
            Some(f) => self.source.paths_between(repo, f, head).await?,
            None => self.source.paths(repo, head).await?,
        }
        .map(Arc::new);
        let mut seen = self.paths_seen.lock();
        if seen.len() >= PATHS_KEPT {
            seen.clear();
        }
        seen.insert(key, p.clone());
        Ok(p)
    }

    /// Whether the change's own services all run [`Row::build`] (none still waits for its deploy).
    pub(super) fn runs_build(&self, r: &Row) -> anyhow::Result<bool> {
        Ok(self.store.services(&r.id)?.iter().filter(|x| x.repo == r.repo).all(|x| x.deployed.as_deref() == Some(r.build())))
    }

    /// Whether every path that differs between `from` and `to` is one `ignore_paths` matches,
    /// and none is `roll.toml` (what runs). `paths` doesn't decide it: another service of the
    /// repo may run what it leaves out. False with no `ignore_paths`, or when that isn't known.
    pub(super) async fn only_ignored(&self, s: &Settings, repo: &str, from: &str, to: &str) -> bool {
        if s.ignore_paths.is_empty() {
            return false;
        }
        match self.paths_of(repo, to, Some(from)).await {
            Ok(paths) => paths.is_some_and(|p| all_ignored(s, &p)),
            Err(e) => {
                warn!(repo, error = %e, "previews: reading what a push changed");
                false
            }
        }
    }

    /// What another repo of the project runs in a preview of `branch`: its own `branch` when it
    /// has one (a feature split across repos previews as one), else its default branch's head
    /// (`default`, when the caller read it already).
    pub(super) async fn head_for(&self, repo: &str, branch: Option<&str>, default: Option<Option<String>>) -> anyhow::Result<Option<String>> {
        if let Some(b) = branch
            && let Some(h) = self.source.head(repo, Some(b)).await?
        {
            return Ok(Some(h));
        }
        match default {
            Some(d) => Ok(d),
            None => self.source.head(repo, None).await,
        }
    }

    /// The preview's secrets resolved as its code gets them, for `consumer` (a start of a service,
    /// a job), unresolved keys left out and said once in its activity (a check fails on them; a
    /// preview starts without them, saying which and why). The leases of the dynamic credentials
    /// among them come back too: the caller keeps them while what it starts runs
    /// ([`Engine::keep_leases`]) or revokes them when it's done.
    /// Also the keys whose values are plain (a host, a port: roll secrets' `plain`, and a followed
    /// key whose field isn't a credential), which a preview's logs may show.
    pub(super) async fn resolve_secrets(&self, r: &Row, untrusted: bool, dynamic: bool, consumer: &str) -> anyhow::Result<(Vec<(String, String)>, Vec<String>, Vec<String>)> {
        let consumer = format!("preview:{}/{consumer}", env_name(&r.id));
        // Keys bound to hosts as placeholders, swapped by its egress proxy: only where its egress
        // goes through that proxy ("Roll only"), and only made by someone (who last saved the
        // rules). A binding never opens egress: `egress_hosts` still decides first.
        let s = self.store.settings(&r.project_id)?;
        let maker = (s.egress_for(r.trusted) == crate::settings::EgressRule::Roll).then(|| self.store.rules_maker(&r.project_id)).transpose()?.flatten();
        let got = match &maker {
            Some(m) => self.secrets.resolve_with_placeholders(&r.project_id, &env_name(&r.id), untrusted, dynamic, &crate::ports::intercept_consumer(&r.id), m).await,
            None => self.secrets.resolve(&r.project_id, &env_name(&r.id), untrusted, dynamic, &consumer).await,
        }
        .map_err(|e| anyhow::anyhow!("secrets: {e:#}"))?;
        // A key bound to a host its egress doesn't allow: a binding never opens egress, so calls
        // there fail; said once, so it doesn't read as a broken key.
        let mut unreachable: Vec<String> = got.placeholders.iter().flat_map(|(k, hosts)| hosts.iter().filter(|h| !crate::settings::egress_allows(&s.egress_hosts, h)).map(move |h| format!("{k} → {h}"))).collect();
        unreachable.sort();
        // What it holds as placeholders, on its record (names and hosts only).
        if maker.is_some() {
            let keys: Vec<crate::HeldKey> = got.placeholders.iter().map(|(k, h)| crate::HeldKey { key: k.clone(), hosts: h.clone() }).collect();
            let _ = self.store.update_intercepted(&r.id, |x| {
                if x.keys != keys {
                    x.keys = keys.clone();
                }
            });
        }
        let new = self.bound_told.lock().insert(r.id.clone(), unreachable.clone()).is_none_or(|before| before != unreachable);
        if new && !unreachable.is_empty() {
            let _ = self.store.log(&r.id, &format!("keys bound to hosts its egress doesn't allow (add them to egress_hosts, or calls there fail): {}", unreachable.join("; ")));
        }
        let mut problems = got.problems.clone();
        problems.sort();
        let new = self.secrets_told.lock().insert(r.id.clone(), problems.clone()).is_none_or(|before| before != problems);
        if new {
            // `KEY: why`: a key with no value is left out (a value that only breaks its type rule
            // is there, and a problem of the whole read names no key).
            let (left_out, other): (Vec<&str>, Vec<&str>) = problems.iter().map(String::as_str).partition(|p| p.split_once(": ").is_some_and(|(k, _)| !k.contains(' ') && !got.values.iter().any(|(have, _)| have == k)));
            for (said, of) in [("left out, so it runs without them until they resolve in roll secrets and it starts again", left_out), ("its secrets have a problem", other)] {
                if !of.is_empty() {
                    let shown: Vec<&str> = of.iter().take(10).copied().collect();
                    let more = of.len().saturating_sub(shown.len());
                    let _ = self.store.log(&r.id, &format!("{said}: {}{}", shown.join("; "), if more > 0 { format!(" (and {more} more)") } else { String::new() }));
                }
            }
        }
        // A followed key: the branch's value for that field, or blank (never the parent's).
        let mut values = got.values;
        let mut plain = got.plain;
        if !got.followed.is_empty() {
            let branches = self.branch_vars(&r.id).await?;
            for (name, kind, parent, field) in got.followed {
                let vars = branches.iter().find(|(k, p, _)| *k == kind && *p == parent).map(|(_, _, v)| v.clone()).unwrap_or_default();
                let value = crate::names::follow(kind, &field, vars);
                values.retain(|(k, _)| *k != name);
                plain.retain(|k| *k != name);
                if !masks::credential_name(&field) {
                    plain.push(name.clone());
                }
                values.push((name, value));
            }
        }
        Ok((values, got.leases, plain))
    }

    /// A start of `service` runs on `leases` now: the previous start's are revoked (that
    /// container is gone), these renewed while it runs ([`Engine::tend_leases`]).
    pub(super) async fn keep_leases(&self, r: &Row, service: &str, leases: &[String]) -> anyhow::Result<()> {
        let now = self.store.now_ms()?;
        // Until the first renewal says: roll secrets' shortest TTL.
        self.store.add_leases(&r.id, service, leases, now + LEASE_MIN_MS)?;
        for old in self.store.leases(Some(&r.id))?.into_iter().filter(|l| l.service == service && !leases.contains(&l.lease)) {
            self.revoke_lease(&r.project_id, &old).await;
        }
        Ok(())
    }

    /// End a lease, forgetting it once roll secrets has (a failure is tried again next pass).
    async fn revoke_lease(&self, project: &str, l: &crate::LeaseRow) {
        match self.secrets.revoke(project, &l.lease).await {
            Ok(()) => {
                let _ = self.store.drop_lease(&l.preview, &l.lease);
            }
            Err(e) => warn!(preview = %l.preview, lease = %l.lease, error = %e, "previews: revoking a dynamic credential"),
        }
    }

    /// What the egress proxies of this node's previews refused since they were last asked: said
    /// in each preview's activity, a host once. Only the previews of the projects whose rules
    /// hold any to listed hosts are read ([`Store::egress_watched`]): with none, no preview is.
    async fn note_refused_egress(&self) {
        let rows = match self.store.egress_watched() {
            Ok(rows) => rows,
            Err(e) => return warn!(error = %e, "previews: reading the previews whose egress is watched"),
        };
        // Each project's rules read once, however many previews it has.
        let mut rules: HashMap<String, Option<Settings>> = HashMap::new();
        for r in rows {
            let Some(s) = rules.entry(r.project_id.clone()).or_insert_with(|| self.store.settings(&r.project_id).ok()) else { continue };
            if s.egress_for(r.trusted) != crate::settings::EgressRule::Roll || s.egress_hosts.is_empty() {
                continue;
            }
            let local = match self.cluster.get() {
                Some(c) => matches!(c.route_async(&preview_key(&r.id)).await, Ok(roll_cluster::Route::Local(_))),
                None => true,
            };
            if !local {
                continue;
            }
            // What roll apps' proxies did for its keys there, on its record (a refusal's reason
            // can name a host its code chose: masked as its logs are).
            let mut on_apps = self.apps.intercepted(&r.id).await;
            if let Some(x) = on_apps.as_mut().filter(|x| !x.refused.is_empty()) {
                match self.masks(&r.id).await {
                    Ok(values) => x.refused = x.refused.iter().map(|h| code_control::ci::mask(h, &values)).collect(),
                    Err(_) => x.refused.clear(),
                }
            }
            let _ = self.store.set_runtime_fact(&r.id, "intercepted_apps", on_apps.as_ref());
            let fresh: Vec<String> = {
                let refused = self.apps.egress_refused(&r.id).await;
                let mut told = self.egress_told.lock();
                let seen = told.entry(r.id.clone()).or_default();
                // At most `EGRESS_TOLD_MAX` hosts said per preview: code trying made-up names
                // mustn't grow this, or push the rest of the activity out.
                let room = EGRESS_TOLD_MAX.saturating_sub(seen.len());
                let mut fresh: Vec<String> = refused.into_iter().filter(|h| !seen.contains(h)).collect();
                let more = fresh.len().saturating_sub(room);
                fresh.truncate(room);
                seen.extend(fresh.iter().cloned());
                if more > 0 && seen.len() >= EGRESS_TOLD_MAX && seen.insert("…".into()) {
                    let _ = self.store.log(&r.id, &format!("its code tried {more} more hosts outside roll (refused); only the first {EGRESS_TOLD_MAX} are named"));
                }
                fresh
            };
            if fresh.is_empty() {
                continue;
            }
            // A name is its code's to choose (`<secret>.example.com`): masked as its logs are.
            let Ok(values) = self.masks(&r.id).await else {
                let _ = self.store.log(&r.id, &format!("its code tried to reach {} hosts outside roll (refused)", fresh.len()));
                continue;
            };
            let fresh: Vec<String> = fresh.iter().map(|h| code_control::ci::mask(h, &values)).collect();
            // `<host> private`: listed, but it resolves only to private addresses.
            let (private, unlisted): (Vec<String>, Vec<String>) = fresh.into_iter().partition(|h| h.ends_with(" private"));
            if !unlisted.is_empty() {
                let _ = self.store.log(&r.id, &format!("its code tried to reach {} (not in the project's egress_hosts): refused", unlisted.join(", ")));
            }
            if !private.is_empty() {
                let names: Vec<&str> = private.iter().map(|h| h.trim_end_matches(" private")).collect();
                let _ = self.store.log(&r.id, &format!("its code tried to reach {}: in egress_hosts, but it resolves only to private addresses (roll's own, the host's or the cloud's): refused", names.join(", ")));
            }
        }
    }

    /// The dynamic credentials this node's previews' services started with: revoked once the
    /// service isn't running here (asleep, failed, removed, moved to another node), renewed when
    /// their end is near. One that can't be renewed (revoked, at its longest life) puts its
    /// service to sleep, so the next request starts it with a new credential, said in the activity.
    pub(super) async fn tend_leases(&self) {
        let Ok(all) = self.store.leases(None) else { return };
        let Ok(now) = self.store.now_ms() else { return };
        let mut held: HashMap<String, Option<Row>> = HashMap::new();
        for l in all {
            if !held.contains_key(&l.preview) {
                let local = match self.cluster.get() {
                    Some(c) => matches!(c.route_async(&preview_key(&l.preview)).await, Ok(roll_cluster::Route::Local(_))),
                    None => true,
                };
                held.insert(l.preview.clone(), if local { self.store.row(&l.preview).ok() } else { None });
            }
            let Some(Some(r)) = held.get(&l.preview) else { continue };
            // Frozen counts: its process keeps the credential and is back on the next request.
            let running = matches!(self.apps.status(&l.preview, &l.service), Some(ServiceState::Running | ServiceState::Deploying)) || self.apps.warm(&l.preview, &l.service);
            if !running || r.desired == Desired::Deleted {
                self.revoke_lease(&r.project_id, &l).await;
                continue;
            }
            if l.expires_at - now > LEASE_RENEW_MS {
                continue;
            }
            match self.secrets.renew(&r.project_id, &l.lease).await {
                Ok(Some(until)) => {
                    let _ = self.store.set_lease_expiry(&l.preview, &l.lease, until);
                }
                Ok(None) => {
                    let _ = self.store.drop_lease(&l.preview, &l.lease);
                    let _ = self.store.log(&l.preview, &format!("a dynamic credential {} started with ended and can't be renewed: it sleeps, and starts with a new one on its next request", l.service));
                    self.apps.sleep(&l.preview, &l.service).await;
                }
                Err(e) => warn!(preview = %l.preview, lease = %l.lease, error = %e, "previews: renewing a dynamic credential"),
            }
        }
    }
}

/// How long a deploy may stay "still going" before the preview fails (a build queue that never
/// moves, say).
const DEPLOY_WAIT_MS: i64 = 20 * 60_000;

/// How many screenshots a node takes at once: `ROLL_PREVIEWS_SCREENSHOT_SLOTS` (1 to 8), else one
/// for every 8 cores, 1 to 4 (a run is two containers of 1 CPU and 1 GiB each: Chromium's and
/// the other browsers').
fn screenshot_slots() -> usize {
    let set = std::env::var("ROLL_PREVIEWS_SCREENSHOT_SLOTS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| (1..=8).contains(n));
    set.unwrap_or_else(|| (std::thread::available_parallelism().map_or(1, |n| n.get()) / 8).clamp(1, 4))
}

/// How many browser tasks a node waits on at once where the browser is a task of its own (the
/// fleet): `ROLL_PREVIEWS_BROWSER_TASKS` (1 to 32), else 4. Each is a Fargate task for a few
/// minutes that costs this node nothing but the wait, so it isn't sized by its cores; a project
/// has one at a time.
fn browser_task_slots() -> usize {
    std::env::var("ROLL_PREVIEWS_BROWSER_TASKS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| (1..=32).contains(n)).unwrap_or(4)
}

/// How many flows' runs a node has at once, every preview's: `ROLL_PREVIEWS_FLOW_SLOTS` (1 to 32),
/// else one for every 4 cores, 1 to 12 (a run is two containers of 1 CPU: its `<service>@flows`
/// and its browser). A preview has [`crate::flows::MAX_FLOW_RUNS`] at most of them; the others
/// wait for a slot, so a node's load is bounded however many flows its previews hold.
fn flow_slots() -> usize {
    let set = std::env::var("ROLL_PREVIEWS_FLOW_SLOTS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| (1..=32).contains(n));
    set.unwrap_or_else(|| (std::thread::available_parallelism().map_or(1, |n| n.get()) / 4).clamp(1, 12))
}

/// roll secrets' shortest lease (a dynamic link's least `ttl_minutes`): what a new lease is taken
/// to last until its first renewal says.
const LEASE_MIN_MS: i64 = 15 * 60_000;
/// How close to its end a lease is renewed (each renewal is in roll secrets' audit log, so not on
/// every pass).
const LEASE_RENEW_MS: i64 = 10 * 60_000;

/// How soon a converge comes back to a deploy that wasn't live yet.
const DEPLOY_POLL_MS: i64 = 10_000;

/// How long a preview's secrets environment outlives its last converge (roll secrets deletes it
/// then, revoking its leases): a preview converges every few minutes while it exists.
const SECRETS_ENV_MARGIN_MS: i64 = 24 * 3_600_000;

/// What a resource is masked with under `s` (empty: nothing): a branch masked with other rules is
/// masked again.
pub(super) fn mask_digest(s: &Settings, res: &ResourceRow) -> String {
    rules_digest(s, &format!("{}:{}", res.kind.as_str(), res.parent))
}

/// The rules a branch's data was made by (`kind:parent`'s): its masks, and where the project's
/// rules make the Postgres resource a subset, the subset's rules too; with either, its relations
/// (what masks are carried along and a subset follows). A branch whose rules moved is made again,
/// and one with a subset's rules is never reset in place: its rows are chosen anew. roll apps'
/// lasting environments are told when to do the same by it ([`Engine::mask_digest`]): one
/// function, so the two can't drift.
pub(super) fn rules_digest(s: &Settings, key: &str) -> String {
    let subset = key.strip_prefix("postgres:").is_some_and(|parent| s.mode_of(Kind::Postgres, parent) == Some(Mode::Subset));
    let mut all = s.masking.get(key).cloned().unwrap_or_default();
    // Masked with no rules (what's masked by default, docs/previews.md "Safe by default"): a
    // digest of its own, so a branch made before that was the default (handed over as it was) is
    // made again, masked.
    let by_default = key.split_once(':').and_then(|(k, parent)| Some((Kind::parse(k).ok()?, parent))).is_some_and(|(kind, parent)| s.mode_of(kind, parent).is_some_and(|mode| s.masks(kind, parent, mode)));
    if all.is_empty() && by_default {
        all.insert("\0by_default".into(), String::new());
    }
    if subset {
        all.insert("\0subset".into(), serde_json::to_string(&s.subset.get(key).cloned().unwrap_or_default()).unwrap_or_default());
    }
    with_relations(&mut all, s.relations_of(key));
    mask_digest_of(Some(&all))
}

/// `rules` (a digest's, not empty) with `relations` in them too, where there are any.
fn with_relations(rules: &mut BTreeMap<String, String>, relations: &[crate::settings::Relation]) {
    if !rules.is_empty() && !relations.is_empty() {
        rules.insert("\0relations".into(), serde_json::to_string(relations).unwrap_or_default());
    }
}

pub(super) fn mask_digest_of(cols: Option<&BTreeMap<String, String>>) -> String {
    let Some(cols) = cols.filter(|c| !c.is_empty()) else { return String::new() };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (k, v) in cols {
        for b in k.bytes().chain([0]).chain(v.bytes()).chain([0]) {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

/// What a masked base is kept under: its rules, and the project whose salt masked it (two
/// projects with one parent and the same rules don't share one: each masks with its own salt).
pub(crate) fn mask_base_digest(project: &str, cols: &BTreeMap<String, String>, relations: &[crate::settings::Relation]) -> String {
    let mut both: BTreeMap<String, String> = cols.iter().map(|(k, v)| (k.clone(), v.clone())).chain([(String::new(), project.to_string())]).collect();
    with_relations(&mut both, relations);
    mask_digest_of(Some(&both))
}

/// The shares of `max_usd_month` (percent) a project is told about, once a month each.
const BUDGET_LEVELS: [u32; 2] = [80, 100];

/// What a service is deployed with (its variables, its access, whether it may read protected
/// secrets), as a digest (FNV-1a: change detection, not a secret): a change to any redeploys it,
/// so a service that lost trust drops what it read.
fn config_fingerprint(vars: &[(String, String)], private: bool, bypass: Option<&str>, trusted: bool, feedback: bool) -> String {
    let mut sorted: Vec<&(String, String)> = vars.iter().collect();
    sorted.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let bypass = ("\0bypass".to_string(), bypass.unwrap_or_default().to_string());
    for (k, v) in sorted.into_iter().chain([&bypass]) {
        for b in k.bytes().chain([0]).chain(v.bytes()).chain([0]) {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}{}{}{}", if private { "p" } else { "" }, if trusted { "t" } else { "" }, if feedback { "f" } else { "" })
}

/// Whether a change gets a preview under the project's rules (approval aside).
fn wants(s: &Settings, c: &ChangeInfo) -> bool {
    if !c.open {
        return false;
    }
    match asks(c) {
        Some(asked) => asked,
        None => !s.manual && (s.drafts || !c.draft) && crate::glob::any(&s.branches, c.branch.as_deref().unwrap_or("*")) && !crate::glob::any(&s.skip_authors, &c.author),
    }
}

/// The paths a head changes (`None`: not known).
type HeadPaths = Option<Arc<Vec<String>>>;

/// The project's variables for a preview of `branch`: `env`, then every `env_for` glob that
/// matches the branch (a preview with none counts as `*`), in the globs' order.
pub(super) fn project_env(s: &Settings, branch: Option<&str>) -> Vec<(String, String)> {
    let branch = branch.unwrap_or("*");
    let mut env: Vec<(String, String)> = s.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (glob, vars) in &s.env_for {
        if crate::glob::matches(glob, branch) {
            for (k, v) in vars {
                set(&mut env, k, v.clone());
            }
        }
    }
    env
}

/// Heads whose paths [`Engine::wanted`] keeps.
const PATHS_KEPT: usize = 4096;

/// Open changes whose word on the project's filters [`Engine::tell_left_out`] keeps.
const LEFT_OUT_KEPT: usize = 4096;

/// Whether `paths` has one the path filters count: matched by `paths` (or `paths` is empty) and
/// not by `ignore_paths`.
fn touches(s: &Settings, paths: &[String]) -> bool {
    use code_control::review::pattern::{any_match, Pattern};
    let take: Vec<Pattern> = s.paths.iter().filter_map(|p| Pattern::new(p)).collect();
    let ignore: Vec<Pattern> = s.ignore_paths.iter().filter_map(|p| Pattern::new(p)).collect();
    paths.iter().any(|p| (take.is_empty() || any_match(&take, p)) && !any_match(&ignore, p))
}

/// Whether every one of `paths` is one `ignore_paths` matches, and none is `roll.toml`.
fn all_ignored(s: &Settings, paths: &[String]) -> bool {
    use code_control::review::pattern::{any_match, Pattern};
    let ignore: Vec<Pattern> = s.ignore_paths.iter().filter_map(|p| Pattern::new(p)).collect();
    paths.iter().all(|p| p != "roll.toml" && any_match(&ignore, p))
}

/// What a change says about its preview: its title's words, or its labels (`no-preview`,
/// `preview`; GitHub's or roll's). A skip wins over an ask.
fn asks(c: &ChangeInfo) -> Option<bool> {
    let label = |n: &str| c.labels.iter().any(|l| l.eq_ignore_ascii_case(n));
    match (title_says(&c.title), label("no-preview"), label("preview")) {
        (Some(false), _, _) | (_, true, _) => Some(false),
        (Some(true), _, _) | (_, _, true) => Some(true),
        _ => None,
    }
}

/// What a change's title says about its preview, as Render's `[skip render]` does: `[skip preview]`
/// (or `[preview skip]`, `[no preview]`) skips it, and `[preview]` asks for one the project's
/// `branches` or `drafts` rules would leave out. `None` leaves it to the rules.
fn title_says(title: &str) -> Option<bool> {
    let t = title.to_ascii_lowercase();
    if ["[skip preview]", "[preview skip]", "[no preview]"].iter().any(|m| t.contains(m)) {
        Some(false)
    } else if t.contains("[preview]") {
        Some(true)
    } else {
        None
    }
}

/// The secrets environment of a preview: its branch name (`pv-<id>`, within roll secrets'
/// 32-character slugs).
pub fn env_name(preview_id: &str) -> String {
    branch_name(preview_id)
}

/// How long after a head is up its browser checks are read for (roll apps runs them once as the
/// deployment goes live).
pub const BROWSER_CHECKS_FOR_MS: i64 = 5 * 60_000;

fn short(rev: &str) -> &str {
    let rev = rev.strip_prefix("cs_").unwrap_or(rev);
    &rev[..rev.len().min(10)]
}


pub mod ask;
pub(crate) mod budget;
mod converge;
pub use converge::MaskedBranch;
mod discover;
mod drains;
mod env;
pub(crate) use env::shared_build_env;
mod kept;
pub mod flows;
mod lasting;
mod main_on_change;
mod masks;
mod page_review;
mod points;
mod replay;
mod seeds;
pub use points::MAX_POINTS;
pub use seeds::{SeedBaseCheck, SeedBaseRepo, SeedBaseStop};
pub mod shell;
pub mod traces;
pub use masks::ErrorMasks;
pub use requests::{CodeWrite, NoteRecording, NotesFilter, error_span};
mod requests;
mod sessions;
mod sign_off;
mod with;
pub use sessions::{Funnel, SESSIONS_SCANNED, SessionsPage};

#[cfg(test)]
mod tests {
    use super::*;

    /// The leader's reseal tick starts no run while the last one goes, and does once it's done.
    #[test]
    fn a_tick_is_skipped_while_its_last_run_goes() {
        let one = OneRun::default();
        let first = one.start().expect("the first tick runs");
        assert!(one.start().is_none(), "skipped while the first runs");
        drop(first);
        assert!(one.start().is_some(), "runs again once it's done");
    }

    #[test]
    fn urls_and_rules() {
        let c = Config { port: Some(7070), domain: "preview.test".into(), ..Config::default() };
        assert_eq!(c.url("web-pr7-shop"), "http://web-pr7-shop.preview.test:7070");
        let https = Config { scheme: "https".into(), port: Some(443), ..c };
        assert_eq!(https.url("x"), "https://x.preview.test");
        let s = Settings { enabled: true, branches: vec!["feat/*".into()], ..Settings::default() };
        let ch = ChangeInfo {
            id: "chg_1".into(),
            repo: "a/b".into(),
            number: 1,
            title: "t".into(),
            branch: Some("feat/x".into()),
            base_branch: None,
            head: "cs_1".into(),
            open: true,
            queued: false,
            draft: false,
            labels: Vec::new(),
            trusted: true,
            approved: false,
            author: String::new(),
            verified_author: None,
            host: None,
            author_from_host: false,
            description_page: None,
            github_pr: None,
            owner_id: String::new(),
        };
        assert!(wants(&s, &ch));
        assert!(!wants(&s, &ChangeInfo { branch: Some("fix/x".into()), ..ch.clone() }));
        assert!(!wants(&s, &ChangeInfo { draft: true, ..ch.clone() }));
        assert!(!wants(&s, &ChangeInfo { title: "Fix typo [Skip Preview]".into(), ..ch.clone() }));
        // A dependency bot's pull request is skipped by its author, unless a person asks.
        let bots = Settings { skip_authors: vec!["*[bot]".into()], ..s.clone() };
        let bump = ChangeInfo { author: "dependabot[bot]".into(), ..ch.clone() };
        assert!(wants(&bots, &ChangeInfo { author: "ada".into(), ..ch.clone() }) && !wants(&bots, &bump));
        assert!(wants(&bots, &ChangeInfo { labels: vec!["preview".into()], ..bump.clone() }), "a label asks");
        assert!(wants(&s, &ChangeInfo { title: "[preview] try the new nav".into(), branch: Some("fix/x".into()), draft: true, ..ch.clone() }));
        assert!(!wants(&s, &ChangeInfo { title: "[preview]".into(), open: false, ..ch.clone() }));
        // Unused for 6 of a week's hours: quiet; within a day: when. A 4-hour TTL warns an hour ahead.
        let h = 3_600_000;
        assert_eq!(goes_soon(0, None, None, 168, 100 * h), None);
        assert_eq!(goes_soon(0, None, None, 168, 150 * h), Some(168 * h));
        assert!(use_extends(0, None, 168, 168 * h));
        // Kept past its TTL: quiet until a day before the keep runs out, then that.
        assert_eq!(goes_soon(0, None, Some(200 * h), 168, 150 * h), None);
        assert_eq!(goes_soon(0, None, Some(200 * h), 168, 180 * h), Some(200 * h));
        assert!(!use_extends(0, None, 168, 200 * h));
        // A branch preview's fixed expiry: using it changes nothing.
        assert_eq!(goes_soon(0, Some(30 * h), None, 168, 0), None);
        assert_eq!(goes_soon(0, Some(30 * h), None, 168, 9 * h), Some(30 * h));
        assert!(!use_extends(0, Some(30 * h), 168, 30 * h));
        assert_eq!(goes_soon(0, None, None, 4, 2 * h), None);
        assert_eq!(goes_soon(0, None, None, 4, 3 * h), Some(4 * h));
        let manual = Settings { manual: true, ..s.clone() };
        assert!(!wants(&manual, &ch));
        let labelled = |l: &[&str]| ChangeInfo { labels: l.iter().map(|x| x.to_string()).collect(), ..ch.clone() };
        assert!(wants(&manual, &labelled(&["Preview"])));
        assert!(!wants(&s, &labelled(&["no-preview"])));
        assert!(!wants(&manual, &labelled(&["preview", "no-preview"])), "a skip wins");
        assert!(wants(&manual, &ChangeInfo { title: "Try the nav [Preview]".into(), ..ch.clone() }));
        let paths = |v: &[&str]| v.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let docs = Settings { ignore_paths: paths(&["docs/", "*.md"]), ..s.clone() };
        assert!(!touches(&docs, &paths(&["docs/a/b.txt", "README.md"])));
        assert!(touches(&docs, &paths(&["README.md", "src/main.rs"])));
        let web = Settings { paths: paths(&["apps/web/**"]), ignore_paths: paths(&["*.md"]), ..s.clone() };
        assert!(touches(&web, &paths(&["apps/web/src/a.ts"])));
        assert!(!touches(&web, &paths(&["apps/web/README.md", "apps/api/x.rs"])));
        assert!(!touches(&web, &[]));
        assert_eq!(env_suffix("prj_ab-c"), "PRJ_AB_C");
    }
}

