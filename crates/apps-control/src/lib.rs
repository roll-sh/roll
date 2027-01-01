//! roll apps (docs/apps/README.md): services in workspace projects, built from roll code repos,
//! uploads or public images, deployed as immutable deployments into environments, and run as
//! instances that scale to zero and wake on the first request.
//!
//! - [`store`]: the catalog (`code_sql`).
//! - [`deploy`]: the deploy queue per service and environment: build, roll out, switch.
//! - [`live`]: an environment's instances on the service's owner: wake, suspend, stop, scale.
//! - [`runtime`]: where instances run (Docker; a fake in tests) and how images are built.
//! - [`public`]: the waking proxy for services' hostnames and ports.
//! - [`api`]: `/v1/apps` (docs/apps/http-api.md).
//!
//! On a fleet every service has one owner, the holder of the lease `apps:service:<id>`, which
//! runs its deploys, instances, cron and meter; other nodes forward to it.

pub mod api;
pub mod audit;
pub mod challenge;
pub mod chat;
pub mod bots;
pub mod attacks;
pub mod attack_mode;
pub mod advice;
pub mod build_steps;
pub mod source;
pub mod visitor_token;
pub mod backups;
pub mod browser;
pub mod moving;
pub mod provenance;
pub mod build_cache;
pub mod layer_cache;
pub mod next_cache;
pub mod hooks;
pub mod tags;
pub mod sites;
pub mod submodules;
pub mod skew;
pub mod site_rules;
pub mod tunnel;
pub mod tcp;
pub mod template;
pub mod template_previews;
pub mod template_rotate;
pub mod template_data;
pub mod template_browse;
pub mod template_history;
pub mod template_saved;
pub mod template_stream;
pub mod udp;
pub mod refs;
pub mod feedback;
pub mod scale;
pub mod registry;
pub mod config;
pub mod cron;
pub mod cut_off;
mod cycle;
pub mod data_copy;
pub mod data_source;
pub mod data_rollback;
pub mod data_follow;
pub mod redis_copy;
pub mod ci_hosts;
pub mod deploy;
pub mod dns;
pub mod errors;
pub mod explain;
pub mod drains;
pub mod export;
pub mod git_source;
pub mod image_upload;
pub mod images;
pub mod integrations;
pub mod jobs;
pub mod live;
pub mod log_where;
pub mod logs;
pub mod mcp_env;
pub mod metrics;
pub mod model;
pub mod net;
pub mod notify;
pub mod otlp;
pub mod pprof;
pub mod profiles;
pub mod public;
pub mod preview_gate;
pub mod preview_seed;
pub mod push;
pub mod resp_cache;
pub mod rotate;
pub mod runtime;
pub mod sandboxes;
pub mod peering;
pub mod signing;
pub mod shell;
pub mod ssh;
pub mod spend;
pub mod store;
pub mod traces;
pub mod views;
pub mod visit;
pub mod vitals;
pub mod csp;
pub mod heartbeats;
pub mod slo;
pub mod prom;
pub mod edge;
pub mod egress_ips;
pub mod region;
pub mod password;
pub mod freeze;
pub mod function;
pub mod board;
pub mod silences;
pub mod status_page;
pub mod vulns;
pub mod checks;
pub mod forms;
pub mod track;
mod uploads;
pub mod open;
pub mod traffic;
pub mod flows;

use integrations::{DomainTls, Resolver, Resources, SecretSource, Sources};
use live::{EnvLive, LiveConfig};
use logs::{LogHub, Stream};
use metrics::Prices;
use model::*;
use parking_lot::Mutex;
use runtime::{Builder, Runtime};
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A page of `GET /v1/apps/services` holds at most this many.
pub const MAX_SERVICES_PAGE: usize = 500;
/// How many rows a grant's page reads at a time while it looks for the ones the grant may read.
const SERVICES_SCAN: usize = 500;
/// How long a deleted service is kept, stopped, for a restore (Railway's 48 hours).
pub const DELETED_KEPT_MS: i64 = 48 * 3600 * 1000;
/// How many environments' left link keys one prune pass tries again (`Apps::retry_left_link_keys_due`).
const LEFT_KEYS_PER_PASS: usize = 50;
use store::{EnvRow, ServiceRow, Store};
pub use audit::Audit;

tokio::task_local! {
    /// The audit entries of the change this task is making ([`Apps::audit_scope`]).
    static AUDIT: Arc<audit::Pending>;
}
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    /// A 409 a client acts on: why, as the answer's `code`, beside what it says.
    #[error("{1}")]
    Refused(Code, String),
    #[error("{0}")]
    TooLarge(String),
    /// Allowed into the route, but not to what it would show (another product's rule).
    #[error("{0}")]
    Forbidden(String),
    /// A 401: the token or session a request came with ended before all of it was here.
    #[error("{0}")]
    SignedOut(String),
    /// 403 `step_up_required`: a signed-in person's session that hasn't proved who it is lately,
    /// asked for what step-up guards (`api::need_fresh`), as roll secrets answers it.
    #[error("{0}")]
    StepUpRequired(String),
    /// 403 with roll secrets' code (`reveal_approval_required`, `lasting_approval_required`): a
    /// person whose reveals there wait on another person's approval, told how to ask
    /// ([`integrations::Approval`]); a lasting one carries its registration. Boxed: the error stays
    /// as small as its other variants (each `Result` in a deep future carries it).
    #[error("{0}")]
    ApprovalRequired(Box<integrations::Approval>),
    /// 403 `not_a_person` (`roll_auth::person_only`): a person's own call from a caller that's no
    /// one (the operator's token, a project's), as rolld's gate answers it first for a grant.
    #[error("{0}")]
    NotAPerson(&'static str),
    /// For a moment only (the service is moving between nodes): a 503, worth a retry.
    #[error("{0}")]
    Unavailable(String),
    /// Nothing was done, as there is no room just now: it may be asked again in so many seconds.
    #[error("{1}")]
    Full(u64, String),
    /// Too soon after the last time (a link's run within its floor): a 429, its `Retry-After` the
    /// seconds to wait.
    #[error("{1}")]
    TooSoon(u64, String),
    /// A database failure, as the reference its own words were logged with where it was made
    /// (`From<code_sql::Error>`). Those words are SQL, table names and values, so the error
    /// never holds them: whatever prints it (an answer, a deployment's `error`, an event, a log
    /// a team reads) says `internal error (ref …)`, to find the line by.
    #[error("internal error (ref {0})")]
    Db(String),
    #[error("{0}")]
    Internal(String),
}

impl From<code_sql::Error> for Error {
    fn from(e: code_sql::Error) -> Self {
        // (Said once in the log, by whoever noticed, and not for each request.)
        if e.is_unavailable() {
            return Error::Unavailable("roll's database doesn't answer just now; try again in a moment".into());
        }
        match e.callers_mistake() {
            Some(why) => Error::BadRequest(why.into()),
            None => Error::Db(db_failed("apps", &e)),
        }
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Internal(outward(&e))
    }
}

/// A database failure's own words into roll's log, and the reference to find them by.
fn db_failed(whose: &str, e: &code_sql::Error) -> String {
    let reference = model::random(10);
    // A write that lost a race is run again by code-sql (this is made inside its closure), and a
    // row that isn't there may be all a caller wanted to know: neither is an error by itself, and
    // when one ends a request its line is still here to find.
    if matches!(e.code(), Some("40001" | "40P01")) || matches!(e, code_sql::Error::NoRows) {
        tracing::info!(%reference, error = %e, "{whose}: a database conflict or a missing row");
    } else {
        tracing::error!(%reference, error = %e, "{whose}: a database error");
    }
    reference
}

/// The rules `ref` is masked under now ([`Resources::mask_digest`]), or that it can't be told.
fn masked_under(resources: &Arc<dyn Resources>, project: &str, kind: LinkKind, r#ref: &str) -> Result<Option<String>> {
    resources.mask_digest(project, kind, r#ref).map_err(|e| {
        tracing::warn!(project, kind = kind.as_str(), r#ref, error = %e, "apps: whether a resource's copy is masked couldn't be told");
        Error::Unavailable("whether its data is masked can't be read now; try again in a moment".into())
    })
}

/// A purge's roll secrets folders as its answer and audit entries say them: the environments
/// whose `/services/<id>` folder went, and those where it stays, with why.
fn folders_answer(folders: &[integrations::FolderGone]) -> Value {
    let deleted: Vec<&str> = folders.iter().filter(|f| f.kept.is_none()).map(|f| f.environment.as_str()).collect();
    let kept: Vec<&integrations::FolderGone> = folders.iter().filter(|f| f.kept.is_some()).collect();
    json!({ "deleted": deleted, "kept": kept })
}

/// The workspace's failure as apps': its database's own words stay in the log too.
pub(crate) fn workspace_failed(e: roll_workspace::Error) -> Error {
    match e {
        roll_workspace::Error::Db(code_sql::Error::Unfit(why)) => Error::BadRequest(why.into()),
        roll_workspace::Error::Db(db) => Error::Db(db_failed("apps: the workspace", &db)),
        e => Error::Internal(e.to_string()),
    }
}

/// An error on its way through `anyhow` (a deploy's), in words for someone outside roll: a
/// database failure that never became an [`Error`] is logged and referred to as one is.
pub(crate) fn outward(e: &anyhow::Error) -> String {
    match e.chain().find_map(|c| c.downcast_ref::<code_sql::Error>()) {
        Some(db) => Error::Db(db_failed("apps", db)).to_string(),
        None => e.to_string(),
    }
}

/// Refuse a body's field that isn't one of `accepted`, naming them: a typo's answer says what
/// the route takes.
pub(crate) fn only_fields(o: &serde_json::Map<String, Value>, accepted: &[&str]) -> Result<()> {
    match o.keys().find(|k| !accepted.contains(&k.as_str())) {
        Some(k) => Err(Error::BadRequest(unknown_field(k, accepted))),
        None => Ok(()),
    }
}

/// "unknown field x: this takes a, b or c".
pub fn unknown_field(k: &str, accepted: &[&str]) -> String {
    match accepted {
        [] => format!("unknown field {k}: this takes none"),
        [one] => format!("unknown field {k}: this takes only {one}"),
        [most @ .., last] => format!("unknown field {k}: this takes {} or {last}", most.join(", ")),
    }
}

/// Why a refusal was refused, for a client to act on without reading its words: the `code`
/// beside `error` (docs/apps/http-api.md, "Error codes", which lists these and what to do about
/// each). Only where the status doesn't already say what to do: a 404, a 400 and a 503 carry
/// none. Each is a 409 but `region_unavailable`, a 400.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// A deploy freeze is on: wait for it, or an admin's `X-Roll-Override: 1`.
    Frozen,
    /// Deploys are held (a person's hold, or the hold after a rollback) and automation's can't
    /// wait beside the live one.
    Held,
    /// The deployment waits for its environment's approvals.
    NeedsApproval,
    /// The environment is paused.
    Paused,
    /// The project is at its spending limit for the month.
    SpendLimit,
    /// Nothing is deployed in the environment yet.
    NotDeployed,
    /// The deployment's image is gone (never built, or pruned).
    ImageGone,
    /// What the request acts on moved on since it was read.
    Stale,
    /// The name (a service's, a hostname) is taken.
    NameTaken,
    /// The domain is another service's: `…/claim` takes it.
    DomainHeld,
    /// The domain's records point elsewhere: `replace: true` swaps them.
    DnsConflict,
    /// What ties the service to its project keeps it there.
    MoveBlocked,
    /// The move changes which project's secrets its environments get: `secrets: "switch"`.
    SecretsSwitch,
    /// The service is offered to another project already.
    AlreadyOffered,
    /// A fixed cap is reached (drains, targets, domains, silences, shells, tunnels, sandboxes,
    /// jobs at once, a project's template previews).
    LimitReached,
    /// The `Idempotency-Key` was used for another deploy.
    IdempotencyKeyReused,
    /// No image goes through roll's registry for this service (no roll packages on the node, a
    /// runtime that can't pull from it, a project that stands for no roll code owner).
    NoRegistry,
    /// `run.region` names a region this deployment doesn't run services in (a 400: the request
    /// is to fix).
    RegionUnavailable,
}

impl Code {
    pub const ALL: [Code; 18] = [
        Code::Frozen,
        Code::Held,
        Code::NeedsApproval,
        Code::Paused,
        Code::SpendLimit,
        Code::NotDeployed,
        Code::ImageGone,
        Code::Stale,
        Code::NameTaken,
        Code::DomainHeld,
        Code::DnsConflict,
        Code::MoveBlocked,
        Code::SecretsSwitch,
        Code::AlreadyOffered,
        Code::LimitReached,
        Code::IdempotencyKeyReused,
        Code::NoRegistry,
        Code::RegionUnavailable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Code::Frozen => "frozen",
            Code::Held => "held",
            Code::NeedsApproval => "needs_approval",
            Code::Paused => "paused",
            Code::SpendLimit => "spend_limit",
            Code::NotDeployed => "not_deployed",
            Code::ImageGone => "image_gone",
            Code::Stale => "stale",
            Code::NameTaken => "name_taken",
            Code::DomainHeld => "domain_held",
            Code::DnsConflict => "dns_conflict",
            Code::MoveBlocked => "move_blocked",
            Code::SecretsSwitch => "secrets_switch",
            Code::AlreadyOffered => "already_offered",
            Code::LimitReached => "limit_reached",
            Code::IdempotencyKeyReused => "idempotency_key_reused",
            Code::NoRegistry => "no_registry",
            Code::RegionUnavailable => "region_unavailable",
        }
    }
}

impl Error {
    /// A service that didn't wake, as a 409 saying `text`, with the code of why when it's one a
    /// client acts on (capped, paused, nothing deployed).
    pub(crate) fn wake(e: &live::WakeError, text: String) -> Error {
        match e {
            live::WakeError::NoDeployment => Error::Refused(Code::NotDeployed, text),
            live::WakeError::Capped => Error::Refused(Code::SpendLimit, text),
            live::WakeError::Paused => Error::Refused(Code::Paused, text),
            _ => Error::Conflict(text),
        }
    }
}

/// How long a custom domain may wait for its DNS before the claim is dropped.
pub const PENDING_CLAIM_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// `env` of `service` (none: a service still to be made) in `project` as rolld's gate names it
/// to a grant (roll-access' apps resolvers: a preview's own environment is `preview`), for a second
/// question of a request's grant inside a route.
/// [`Apps::functions_service`]'s key in the names' cache: no service's name has a `#`.
const FUNCTIONS_OF: &str = "#functions";

/// A resource as rolld's gate would build it, for a second check inside one request. `protected`:
/// [`Apps::env_protected`]'s answer for it (`None`: not known, which no rule limited to
/// unprotected resources reaches).
pub fn gate_resource(project: &str, service: Option<&str>, env: &str, ephemeral: bool, protected: Option<bool>) -> roll_auth::scope::Resource {
    let environment = if ephemeral { "preview".to_string() } else { env.to_string() };
    roll_auth::scope::Resource { product: "apps".into(), id: service.map(str::to_string), project: Some(project.to_string()), protected, environment: Some(environment), ..Default::default() }
}

/// What a request that changes the code production runs brings to [`Apps::check_production_code`]
/// (review 30, finding 1): whether its session is fresh (`api::need_fresh`), whether it may also
/// `reveal` on a resource (`Grant::allows`, a person's own token within their session too), and who
/// asks roll secrets. `what` is what was asked, for the 403 (review 32, finding 6).
pub struct ProductionCode<'a> {
    pub what: &'a str,
    pub fresh: Result<()>,
    pub reveals: &'a (dyn Fn(&roll_auth::scope::Resource) -> bool + Send + Sync),
    pub who: integrations::Asker<'a>,
}

/// Whether a service's settings, changed from `was` to `now`, run code in production that wasn't
/// there (review 30, finding 1): another source, another build (but for when it runs or on what
/// size: `watch`, `timeout_s`, `size`, `spa`), another start, pre-deploy or health command, or a
/// schedule's command or a sidecar that wasn't there. `preview_seed` and `teardown` run only in
/// previews. Removing one runs nothing new.
fn runs_new_code(was: &ServiceRow, now: &ServiceRow) -> bool {
    let build = |b: &Build| Build { watch: None, timeout_s: None, size: None, spa: None, ..b.clone() };
    let (a, b) = (&was.run, &now.run);
    was.source != now.source
        || build(&was.build) != build(&now.build)
        || (&a.start, &a.pre_deploy, &a.health_command) != (&b.start, &b.pre_deploy, &b.health_command)
        || b.schedules.iter().any(|s| !s.command.is_empty() && !a.schedules.iter().any(|o| o.command == s.command))
        || b.sidecars.iter().any(|s| !a.sidecars.contains(s))
}

/// What a same-environment `roll://` reference nobody is bound to says at `now`, in a deploy's
/// log and the environment's notices while it still resolves, and as its refusal from `until`
/// (unix ms) on.
pub fn unbound_ref_notice(until: i64, now: i64) -> String {
    let day = chrono::DateTime::from_timestamp_millis(until).map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default();
    match now < until {
        true => format!("re-save this reference to keep it working: it was set before roll apps bound references to who chose them, and it reads as the service only until {day}"),
        false => format!("re-save this reference: it was set before roll apps bound references to who chose them, and it's refused since {day}"),
    }
}

/// Where a person asks for an approved reveal in `env` of `project`: its requests in the
/// dashboard's secrets (`reveal_approval_required`'s `link`), the ask filled in with the folder and
/// keys that were refused where they're known (review 32, nit 1).
pub fn reveal_request_link(project: &str, env: &str, path: Option<&str>, keys: &[String]) -> String {
    let q = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let mut link = format!("/dashboard/projects/{}/secrets?env={}&tab=requests", q(project), q(env));
    if let Some(p) = path {
        link += &format!("&path={}", q(p));
    }
    if !keys.is_empty() {
        link += &format!("&keys={}", q(&keys.join(",")));
    }
    link
}

/// The ownership key of a service.
pub fn lease_key(service: &str) -> String {
    format!("apps:service:{service}")
}

#[derive(Clone, Debug)]
pub struct AppsConfig {
    pub home: PathBuf,
    /// Generated hostnames are `<slug>.<domain>`.
    pub domain: String,
    /// How generated URLs are written: scheme, and the port when it isn't the scheme's own.
    pub scheme: String,
    pub url_port: Option<u16>,
    /// A loopback-free port of its own per environment, from this range (one node only).
    pub ports: Option<(u16, u16)>,
    /// TCP services' ports (`run.tcp`), and the host clients reach them at (one node only).
    pub tcp_ports: Option<(u16, u16)>,
    /// UDP services' ports (`run.udp`), at `tcp_host` too (one node only).
    pub udp_ports: Option<(u16, u16)>,
    pub tcp_host: String,
    /// Where people reach the SSH listener (`ROLL_APPS_SSH_LISTEN`): its host and port, as
    /// `GET /v1/apps/ssh` shows them. None: no SSH listener.
    pub ssh: Option<(String, u16)>,
    /// Domains users can't add as custom domains (roll's own).
    pub reserved: Vec<String>,
    /// What custom domains point a CNAME at (default: the environment's own hostname).
    pub cname_target: Option<String>,
    pub build_timeout: Duration,
    /// The cluster's epochs outlive its nodes though it's kept in memory: a test's fleet. (A
    /// single node's begin again at 1 with every start, and fence nothing.)
    pub epochs_kept: bool,
    /// How often a push's build looks for a newer push that replaces it.
    pub supersede_every: Duration,
    /// How often the notifier queues and sends what's due (2 s).
    pub notify_every: Duration,
    /// How long a host's answer is kept on a node that didn't change it (1 s).
    pub host_ttl: Duration,
    /// How long a drain's short batch waits for more lines before it goes (1 s).
    pub drain_linger: Duration,
    /// How long a search drain's replaced key still works (60 s): other nodes send with it until
    /// they read the drain again (every 30 s), and a batch on its way retries with it.
    pub drain_key_grace: Duration,
    pub live: LiveConfig,
    pub prices: Prices,
    /// The biggest `roll up` upload.
    pub upload_max: usize,
    /// What uploads take of this node's memory at once, on their way to where they're stored (roll previews' too).
    pub uploads: roll_uploads::Room,
    /// The dashboard (roll code's `web_url`): a private preview's 401 page links into it.
    pub web_url: Option<String>,
    /// Where people reach this API from outside (`ROLL_CODE_PUBLIC_URL`): an email notification's
    /// one-click unsubscribe link goes there. None: mail carries no such link.
    pub api_url: Option<String>,
    /// How long a sign-in-gated environment trusts a visitor's session before it asks again
    /// whether they may still open the project ([`integrations::Visitors`]).
    pub visitor_recheck: Duration,
    /// Where an instance sends its traces (OTLP/HTTP): the apps listener's base (public traffic's,
    /// never the API's: `http://127.0.0.1:7080`, made reachable from instances by the runtime), or
    /// the public apps address on a fleet. None: traces can't be turned on.
    pub otlp_base: Option<String>,
    /// URLs a tenant chooses may be private addresses and plain HTTP: notification targets, and
    /// registries whose names resolve to one (local development and tests only:
    /// `ROLL_APPS_ALLOW_PRIVATE`).
    pub allow_private: bool,
    /// How long a copy may follow its source (`data_follow`) before the minute's pass ends it
    /// as abandoned: a slot left on the source keeps its WAL. A warning event goes out a day
    /// before (a seventh of it, when it's shorter than a week). Seven days.
    pub copy_follow_max: Duration,
    /// An open daemon (no admin token: rolld's gate puts no `Operator` on a request): a request
    /// that's neither a user's token nor a signed-in person's is the operator's, as roll-mcp reads it.
    pub open: bool,
    /// PagerDuty's Events API v2 and Opsgenie's Alert API, per region (`us`, `eu`): fixed, never
    /// a tenant's URL ([`notify`]'s on-call targets). Tests point them at their own servers.
    pub oncall_apis: OncallApis,
    /// The DNS providers a custom domain's records are written at for the customer (AWS STS and
    /// Route 53, Google's STS, IAM credentials and Cloud DNS, DigitalOcean): fixed, never a
    /// tenant's URL ([`dns`]). Tests point them at their own servers.
    pub dns_apis: dns::DnsApis,
    /// Between two passes over spend limits (`spend`).
    pub spend_every: Duration,
    /// What an account may use a month over all its projects, in US dollars at `prices`
    /// (`ROLL_APPS_ACCOUNT_USD`; docs/apps/README.md, "An account's allowance"). None: no limit.
    pub account_usd: Option<f64>,
    /// The most vCPUs a service may ask for at once, its CPU times its instances
    /// (`ROLL_APPS_SERVICE_VCPUS`): the fleet's capacity is everybody's. None: no limit.
    pub service_vcpus: Option<f64>,
    /// A failed cron run's first retry waits this long, each next one twice as long (10 min at most).
    pub cron_retry_after: Duration,
    /// Where ECR's API is asked for a registry login's token, instead of each region's (tests'
    /// fake). The operator's setting, never a tenant's.
    pub ecr_endpoint: Option<String>,
    /// Built deployments each environment keeps to roll back to; older ones' images go
    /// ([`Apps::prune`]).
    pub keep_deployments: usize,
    /// And every one that ended within this (draining, skew protection, a quick rollback).
    pub keep_recent: Duration,
    /// Template previews (a preview's own MySQL, MongoDB or RabbitMQ) open at once per project,
    /// on this node's budget: each runs a database of its own (up to 1 CPU and 1 GiB while awake,
    /// and its volume). 0: none.
    pub template_previews: usize,
    /// Template previews open at once across every project, on this node's disk
    /// (`ROLL_APPS_TEMPLATE_PREVIEWS_NODE`). The catalog doesn't say which node holds a volume
    /// (a template's owner can move, and the fleet refuses volumes), so the deployment's count is
    /// held to it: on one node, the node's. 0: every new one is refused.
    pub template_previews_node: usize,
    /// Where services run ([`region`]): `ROLL_APPS_REGION`, else the edge's, else `local`.
    pub regions: region::Regions,
    /// The addresses services' outbound connections leave from (`ROLL_APPS_EGRESS_IPS`;
    /// [`egress_ips`]). Empty: not said.
    pub egress_ips: Vec<std::net::IpAddr>,
}

impl AppsConfig {
    pub fn new(home: PathBuf) -> AppsConfig {
        AppsConfig {
            home,
            domain: "apps.localhost".into(),
            scheme: "http".into(),
            url_port: Some(7080),
            ports: None,
            tcp_ports: None,
            udp_ports: None,
            tcp_host: "127.0.0.1".into(),
            ssh: None,
            reserved: Vec::new(),
            cname_target: None,
            build_timeout: Duration::from_secs(30 * 60),
            epochs_kept: false,
            supersede_every: Duration::from_secs(3),
            notify_every: Duration::from_secs(2),
            host_ttl: Duration::from_secs(1),
            drain_linger: Duration::from_secs(1),
            drain_key_grace: Duration::from_secs(60),
            live: LiveConfig::default(),
            prices: Prices::default(),
            upload_max: 512 << 20,
            uploads: roll_uploads::Room::new(512 << 20),
            web_url: None,
            api_url: None,
            visitor_recheck: Duration::from_secs(300),
            otlp_base: None,
            allow_private: false,
            copy_follow_max: Duration::from_secs(7 * 86_400),
            open: false,
            oncall_apis: OncallApis::default(),
            dns_apis: dns::DnsApis::default(),
            spend_every: Duration::from_secs(30),
            account_usd: None,
            service_vcpus: None,
            cron_retry_after: Duration::from_secs(30),
            ecr_endpoint: None,
            keep_deployments: 10,
            keep_recent: Duration::from_secs(24 * 3600),
            template_previews: 5,
            template_previews_node: 50,
            regions: region::Regions::default(),
            egress_ips: Vec::new(),
        }
    }
}

/// What roll apps runs on.
pub struct Deps {
    pub runtime: Arc<dyn Runtime>,
    pub builder: Arc<dyn Builder>,
    pub sources: Option<Arc<dyn Sources>>,
    pub secrets: Arc<dyn SecretSource>,
    pub resources: Arc<dyn Resources>,
    pub resolver: Arc<dyn Resolver>,
    /// Custom domains' certificates.
    pub tls: Arc<dyn DomainTls>,
    pub objects: Option<pg_storage::Objects>,
    pub cluster: Arc<roll_cluster::Cluster>,
    pub workspace: Option<Arc<roll_workspace::Workspace>>,
}

/// What a read found: `Ok(None)` when it isn't there, `Err` when it couldn't be read, for rolld's gate.
pub fn known<T>(read: Result<T>) -> std::result::Result<Option<T>, String> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub struct Apps {
    pub cfg: AppsConfig,
    pub store: Store,
    pub deps: Deps,
    pub logs: Arc<LogHub>,
    lives: Mutex<HashMap<String, Arc<EnvLive>>>,
    /// Environments whose service went to another node, until nothing here counts for them any more: what this node was still answering
    /// then ends here. What they count is written as the others' is ([`Apps::flush_meters`]).
    left: Mutex<Vec<Arc<EnvLive>>>,
    /// Held while counters are written: a stop's last flush waits for one under way, which has taken its share already.
    flushing: tokio::sync::Mutex<()>,
    queues: Mutex<HashMap<String, Arc<Notify>>>,
    cancels: Mutex<HashMap<String, CancellationToken>>,
    /// Jobs running on this node: id → its environment (`env_key`). Bounded per environment and
    /// per node, and canceled when the environment goes from this node.
    running_jobs: Mutex<HashMap<String, String>>,
    /// Which of them are data copies (`data_copy`): one at a time in an environment.
    copies: Mutex<std::collections::HashSet<String>>,
    /// The copies' own logins this process still uses (what ends each, `copy_logins`' `kept`):
    /// the minute's pass ends every other one of a service this node has.
    copy_logins: Mutex<std::collections::HashSet<String>>,
    /// The stay each service's fence was raised for ([`Apps::fence`]).
    fenced: Mutex<HashMap<String, u64>>,
    /// The rollbacks with their data this process is driving (`data_rollback.rs`): one driver each.
    data_rollbacks: Mutex<std::collections::HashSet<String>>,
    /// Followed copies (`data_follow`) whose cutover or end runs in this process now: the
    /// minute's pass leaves them alone. And when it next tries to end one whose end failed.
    pub(crate) follows_busy: Mutex<std::collections::HashSet<String>>,
    pub(crate) follow_retry_at: Mutex<HashMap<String, i64>>,
    /// Cron runs this process runs now (a takeover's cleanup spares them).
    /// Cron runs going on this node: run id → (service, environment).
    pub(crate) running_runs: Mutex<HashMap<String, (String, String)>>,
    /// What each public host named lately ([`Apps::env_for_host`]): when, at which
    /// `hosts_gen`, and the answer.
    hosts: Mutex<HashMap<String, HostAnswer>>,
    hosts_gen: std::sync::atomic::AtomicU64,
    /// A `pv-` environment's hosts across its project's services, as last read
    /// ([`Apps::preview_hosts`]): when, at which `hosts_gen`, and the answer.
    preview_hosts_seen: Mutex<HashMap<String, preview_gate::Seen>>,
    /// Job containers this node runs at once, whatever jobs they belong to ([`jobs`]).
    job_slots: Arc<tokio::sync::Semaphore>,
    /// Services whose project reached its spend limit this month (`spend`), as last read.
    capped: Mutex<std::collections::HashSet<String>>,
    /// Those of them whose account used its allowance (`AppsConfig::account_usd`), or whose plan
    /// covers no more (true).
    over_allowance: Mutex<std::collections::HashMap<String, bool>>,
    payers: std::sync::OnceLock<Arc<dyn integrations::Payers>>,
    /// Held while the capped services are read and applied ([`Apps::refresh_capped`]).
    capped_refresh: tokio::sync::Mutex<()>,
    /// roll previews' notes for a preview's feedback button ([`Apps::set_feedback_notes`]).
    notes: std::sync::OnceLock<Arc<dyn integrations::FeedbackNotes>>,
    /// The answers this node's proxy gave session-keeping visitors on `pv-` hosts, for their
    /// sessions' waterfalls ([`feedback::RequestLog`]).
    pub(crate) request_log: feedback::RequestLog,
    /// Builds' layer cache in roll storage, which every node reads ([`Apps::set_layer_cache`]).
    pub(crate) layer_cache: std::sync::OnceLock<Arc<layer_cache::LayerCache>>,
    /// roll previews' share links for a preview's host ([`Apps::set_preview_shares`]).
    shares: std::sync::OnceLock<Arc<dyn integrations::PreviewShares>>,
    /// Whether whoever made a saved query's link may still make it ([`Apps::set_link_makers`]).
    link_makers: std::sync::OnceLock<Arc<dyn integrations::LinkMakers>>,
    /// Where a name under a project's preview domain no environment holds goes (roll previews).
    preview_router: std::sync::OnceLock<Arc<dyn integrations::PreviewRouter>>,
    /// What writes a customer's DNS records with their token (`…/domains/{host}/configure`).
    dns_writer: std::sync::OnceLock<Arc<dyn integrations::DnsWriter>>,
    /// roll previews' snapshots from a team's tests (`POST /__roll/snapshot` on a preview).
    pub(crate) preview_snapshots: std::sync::OnceLock<Arc<dyn integrations::PreviewSnapshots>>,
    /// roll previews' branch pushes ([`Apps::set_git_pushes`]).
    pub(crate) pushes: std::sync::OnceLock<Arc<dyn integrations::GitPushes>>,
    /// roll's GitHub App ([`Apps::set_github_app`]).
    github: std::sync::OnceLock<Arc<dyn integrations::GitHubApp>>,
    /// Email to projects' owners (`notify`), once rolld has accounts.
    mail: std::sync::OnceLock<Arc<dyn integrations::Mailbox>>,
    /// roll code's chat ops (`chat` targets), once rolld has roll code.
    chat: std::sync::OnceLock<Arc<dyn integrations::ChatOps>>,
    /// People's SSH keys, for the SSH listener ([`crate::ssh`]).
    ssh_keys: std::sync::OnceLock<Arc<dyn integrations::SshKeys>>,
    /// The SSH server's connection counts on this node, once it serves ([`Self::ssh_connections`]).
    ssh_limits: std::sync::OnceLock<Arc<ssh::Limits>>,
    /// rolld's whole API behind its gate: what a press in chat calls, as the person who pressed.
    gated: std::sync::OnceLock<axum::Router>,
    explainer: std::sync::OnceLock<Arc<dyn integrations::Explainer>>,
    /// ECR logins' tokens by service: (the token, when it expires, unix ms).
    ecr_tokens: Mutex<HashMap<String, (String, i64)>>,
    /// roll packages (rolld sets it): images in roll's own registry.
    packages: std::sync::OnceLock<Arc<dyn integrations::Packages>>,
    /// When each service's roll registry login was minted (unix ms): the reaper mints the next
    /// before its hour runs out.
    roll_logins: Mutex<HashMap<String, i64>>,
    /// Instances' OIDC tokens by `<service>/<env>/<aud>`: (the token, when it expires, unix ms).
    pub(crate) oidc_tokens: Mutex<HashMap<String, (String, i64)>>,
    /// When a deployment's explanation last failed (unix ms): asked again at most a minute later,
    /// as a kept one is (each try is charged to the repo's owner).
    pub(crate) explain_failed: Mutex<HashMap<String, i64>>,
    pushers: push::Pushers,
    /// Who may still open a project's environments ([`Apps::set_visitors`]).
    pub(crate) visitors: std::sync::OnceLock<Arc<dyn integrations::Visitors>>,
    pub(crate) cut_offs: std::sync::OnceLock<Arc<dyn integrations::CutOffs>>,
    /// The tokens that name a service by its id ([`Apps::set_service_grants`]).
    pub(crate) service_grants: std::sync::OnceLock<Arc<dyn integrations::ServiceGrants>>,
    /// Where visitors a provider vouches for start signing in (`access.sso`); none: not here.
    pub(crate) visitor_sign_in: std::sync::OnceLock<Arc<dyn integrations::VisitorSignIn>>,
    /// How previews' `bypass_issuers`' keys are fetched (rolld's guarded client), set once; none:
    /// no CI token opens anything.
    oidc: std::sync::OnceLock<Arc<dyn roll_oidc::Fetch + Send + Sync>>,
    /// Their issuers' keys, cached by roll-oidc's rules. A token's verdict is never kept.
    oidc_keys: Arc<roll_oidc::Keys>,
    /// Log drains whose batch came back (the drainer sends the next).
    drain_done: Arc<Mutex<Vec<String>>>,
    /// Projects whose drains changed on this node: the drainer reads theirs again (only theirs).
    pub(crate) drains_dirty: Mutex<std::collections::HashSet<String>>,
    /// Previews' runtime lines on their way to the drainer ([`Apps::drain_preview_lines`]), and
    /// its end of the channel until it starts.
    pub(crate) preview_lines: tokio::sync::mpsc::Sender<drains::PreviewBatch>,
    pub(crate) preview_lines_rx: Mutex<Option<tokio::sync::mpsc::Receiver<drains::PreviewBatch>>>,
    /// Environments' finished minutes on their way to the drainer, for search drains that take
    /// metrics ([`Apps::flush_meters`] hands over only those of the services in `drain_minutes_for`:
    /// the services of projects with such a drain).
    pub(crate) drain_minutes: tokio::sync::mpsc::Sender<drains::MinuteBatch>,
    pub(crate) drain_minutes_rx: Mutex<Option<tokio::sync::mpsc::Receiver<drains::MinuteBatch>>>,
    pub(crate) drain_minutes_for: Mutex<std::collections::HashSet<String>>,
    /// Status pages' rows and incidents as last read ([`status_page::serve`]).
    pub(crate) status_cache: status_page::StatusCache,
    /// When this node last swept status pages' stale incidents (unix ms).
    status_swept: std::sync::atomic::AtomicI64,
    /// When owned environments' logs were last expired (hourly, [`Apps::expire_logs_pass`]).
    logs_expired: std::sync::atomic::AtomicI64,
    /// The interception CA each closed network's proxy serves, by network: one CA a project
    /// environment (roll secrets' consumer), shared by every closed service there. When roll
    /// secrets answers another (near its end, ended early, a host bound since), the services'
    /// instances are moved to bundles trusting both before the proxy switches.
    pub(crate) intercept_cas: Mutex<HashMap<String, crate::deploy::Serving>>,
    /// The next CA a closed network's proxy switches to once every service on it trusts it.
    pub(crate) intercept_pending: Mutex<HashMap<String, crate::deploy::Serving>>,
    /// When each closed environment's instances may be moved to a new CA again (at most every ten
    /// minutes, an hour after a move that failed, whatever answers in between), and what couldn't
    /// be read when that was last looked at, which a move waits for.
    pub(crate) intercept_renewing: Mutex<HashMap<String, (i64, Option<live::Unread>)>>,
    /// Pushes whose checks passed and whose deploy couldn't be queued, by [`deploy::waiting`]:
    /// since when ([`Self::settle_ci_waits`]).
    pub(crate) ci_failing: Mutex<HashMap<String, i64>>,
    /// Closed environments whose running instances may trust a CA their proxy doesn't serve
    /// (adopted after a takeover, woken while their template was made again): moved again until
    /// a deploy of theirs is live.
    pub(crate) intercept_stale: Mutex<std::collections::HashSet<String>>,
    /// Templates made for deployment URLs (`deployment_template`), kept a minute: each would make
    /// a closed environment's placeholders again.
    viewed_templates: Mutex<HashMap<String, (Arc<live::Template>, std::time::Instant)>>,
    /// Per `<service>/<env>`: held by a restore while it writes another's data into a preview, and
    /// by a trust drop before it deletes it ([`Apps::seed_lock`]).
    seed_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Each private network's peer as it last went (`running`, `failed: …`), by environment.
    pub(crate) peer_status: Mutex<HashMap<String, String>>,
    /// One change to an environment's peer at a time (a PUT, a deploy and the minute's check
    /// would otherwise take down each other's half-made peer).
    pub(crate) peer_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// A failing peer's tries so far and when the minute's check may try it again.
    pub(crate) peer_backoff: Mutex<HashMap<String, (u32, i64)>>,
    /// When each deployment URL's visit was last written down (a view's prune clock).
    viewed_touched: Mutex<HashMap<String, std::time::Instant>>,
    /// When closed environments' CAs were last checked (each minute).
    intercepts_checked: std::sync::atomic::AtomicI64,
    /// Private environments' token hashes, by environment, as the owner last read or set them.
    access: Mutex<HashMap<String, Option<Access>>>,
    /// Bumped by every change to the access cache: a cold read caches what it read only if
    /// nothing changed meanwhile (a token rotated while it read would otherwise come back).
    access_gen: std::sync::atomic::AtomicU64,
    /// Signed-in visitors' sessions this node has looked up, by their hash.
    visits: Mutex<HashMap<String, visit::Seen>>,
    /// When each turned-away visitor's `visit.denied` was last recorded (service, environment,
    /// email): at most one in ten minutes each.
    visit_denials: Mutex<HashMap<String, i64>>,
    /// Web Vitals beacons kept this minute, by environment: (minute, count).
    pub(crate) vitals_seen: Mutex<HashMap<String, (i64, u32)>>,
    /// CSP report requests taken this minute, by environment: (minute, count).
    pub(crate) csp_seen: Mutex<HashMap<String, (i64, u32)>>,
    /// Custom events taken this minute, per environment ([`track`]).
    pub(crate) events_seen: Mutex<HashMap<String, (i64, u32)>>,
    /// Form submissions taken this minute, per environment ([`forms`]).
    pub(crate) forms_seen: Mutex<HashMap<String, (i64, u32)>>,
    /// Uptime checks' last results here, on the owner ([`checks`]), by environment and name.
    pub(crate) check_states: Mutex<HashMap<String, checks::Run>>,
    /// Browser checks running now: each one's token, and its service and environment
    /// ([`browser`]).
    pub(crate) check_tokens: Mutex<HashMap<String, (String, String)>>,
    /// The checker images built on this node ([`browser`]).
    pub(crate) checker_images: Mutex<std::collections::HashSet<String>>,
    /// When each browser check's last failure was kept, by `<service>/<env>/<check>`.
    pub(crate) check_failures: Mutex<HashMap<String, i64>>,
    /// Each browser check's last lab metrics, by `<service>/<env>/<check>`.
    pub(crate) check_metrics: Mutex<HashMap<String, serde_json::Value>>,
    /// Each preview environment's running head checks, ended by the next head's.
    pub(crate) preview_check_runs: Mutex<HashMap<String, tokio_util::sync::CancellationToken>>,
    /// A pass of daily rescans is running, and when live deployments were last looked at for
    /// one ([`vulns`]).
    pub(crate) rescanning: std::sync::atomic::AtomicBool,
    pub(crate) rescan_looked: std::sync::atomic::AtomicI64,
    /// When each environment's log was last looked at for new errors ([`errors`]).
    pub(crate) errors_seen: Mutex<HashMap<String, i64>>,
    /// Manual rollouts waiting for a person, by deployment: what they say, and the wake.
    pub(crate) rollout_waits: Mutex<HashMap<String, deploy::RolloutWait>>,
    /// Path schedules whose call is still out (`sched:<service>/<env>/<name>`): the next due
    /// time is skipped, as a command's is while its job runs.
    pub(crate) calling: Mutex<std::collections::HashSet<String>>,
    /// Environments a scheduled restart (`run.restart_every_h`) is replacing an instance of, or
    /// waits to try again after a failed one: until when (unix ms; `i64::MAX` while it goes).
    pub(crate) cycling: Mutex<HashMap<String, i64>>,
    /// Each environment's `needs_deploy` as last worked out (it decrypts every variable and asks
    /// each linked product for its own): when, the settings generation and active deployment it
    /// was for, and the answer. Good for a minute, or until either moves.
    needs: Mutex<HashMap<String, NeedsDeploy>>,
    /// Bumped by every change a deployment's fingerprint reads (settings, variables, links).
    settings_gen: std::sync::atomic::AtomicU64,
    /// A service changed (a deploy moved, someone changed something): its id, for the pages
    /// that follow it (`GET …/changes`). On the owner, as every such change is.
    changes: tokio::sync::broadcast::Sender<String>,
    /// The hourly volume backups are running (on their own task).
    backing_up: std::sync::atomic::AtomicBool,
    /// Watched tags are being checked (on their own task).
    watching: std::sync::atomic::AtomicBool,
    watching_bases: std::sync::atomic::AtomicBool,
    watching_secrets: std::sync::atomic::AtomicBool,
    /// Environments whose project secrets are long-polled here ([`Apps::watch_secrets_of`]), by
    /// [`env_key`]: one task each, on the owner.
    pub(crate) secret_watches: Mutex<std::collections::HashSet<String>>,
    /// Scaling workers' backlogs are being read (on their own task).
    scaling: std::sync::atomic::AtomicBool,
    /// Instances' traffic counters are being read ([`flows`], on their own task).
    sampling_flows: std::sync::atomic::AtomicBool,
    /// Web services' answers a shared cache may keep, per environment (`resp_cache`).
    pub(crate) responses: resp_cache::ResponseCache,
    /// Images made by `/__roll/image` on this node ([`images::ImageCache`]).
    pub(crate) images: images::ImageCache,
    /// Static sites' file indexes, by image digest, as this node read them.
    sites: Mutex<HashMap<String, Arc<sites::Site>>>,
    /// Per environment, for the live site's key: its earlier static deployments' site keys.
    earlier_sites: Mutex<HashMap<String, sites::EarlierSites>>,
    /// Each environment's deployments a request may name ([`skew`]), by its live one.
    pub(crate) skew: Mutex<HashMap<String, skew::Earlier>>,
    /// Long polls of each environment's runtime config held on this node ([`public`]).
    pub(crate) config_waiters: Mutex<HashMap<String, usize>>,
    /// OTLP exports this node unpacks and reads at once ([`public`]): past them, 503. A permit is
    /// held until the read ends, even when its sender has gone.
    pub(crate) otlp_reads: Arc<tokio::sync::Semaphore>,
    /// Each environment's exports on this node, sent or being read ([`public`]): at most two.
    pub(crate) otlp_env_reads: Mutex<HashMap<String, usize>>,
    /// Each project's exports whose bodies are coming in to this node ([`public`]): at most four,
    /// so slow senders can't hold every place of the node's.
    pub(crate) otlp_project_sends: Mutex<HashMap<String, usize>>,
    /// Profiles each environment sent this minute ([`profiles`]): the minute and how many.
    pub(crate) profile_rate: Mutex<HashMap<String, (i64, u32)>>,
    /// What each environment's kept profiles take by hour, as this node counts it, against
    /// [`profiles::BUDGET`].
    pub(crate) profile_stored: Mutex<HashMap<String, std::collections::BTreeMap<i64, u64>>>,
    /// Merged reads of profiles at once ([`profiles::MERGES`]).
    pub(crate) profile_merges: tokio::sync::Semaphore,
    /// `(service, name)` → the id of the service of that name in its project, as of when.
    service_names: Mutex<HashMap<(String, String), NameLookup>>,
    /// A site being loaded, per key: one load at a time (the rest wait for it).
    site_loads: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Environments in a crash loop whose event is written (one per loop).
    looping: Mutex<std::collections::HashSet<String>>,
    /// Each metric alert's run of judgments past its threshold (`service/env/name/sum`).
    metric_streaks: Mutex<std::collections::HashMap<String, u8>>,
    /// For notification targets: public addresses only, no redirects.
    notify_client: reqwest::Client,
    /// A static site's proxy rewrites to other sites (`_redirects`' `https://… 200`): public
    /// addresses only, no redirects followed, 30 s.
    pub(crate) site_proxy_client: reqwest::Client,
    /// Scrapes of instances' own Prometheus endpoints ([`prom`]): loopback, no redirects, no
    /// proxy; and which environments' last scrape failed (said once).
    pub(crate) scrape_client: reqwest::Client,
    pub(crate) scrape_errors: Mutex<std::collections::HashSet<String>>,
    /// The key edge functions' `next` addresses are signed with ([`edge`]), once read; and which
    /// edge functions were said not to run (once each).
    pub(crate) edge_key: Mutex<Option<Vec<u8>>>,
    pub(crate) edge_noted: Mutex<std::collections::HashSet<String>>,
    /// Crawlers' addresses checked against their operators' DNS ([`bots`]).
    pub(crate) bots_verified: bots::Verified,
    /// Projects' keys for their visitors' tokens, and the tokens made ([`visitor_token`]).
    pub(crate) visitor_keys: Mutex<HashMap<String, (Vec<u8>, String)>>,
    pub(crate) visitor_tokens: Mutex<HashMap<String, (String, i64)>>,
    /// The key visitors' sign-in requests are signed with, once read ([`visit`]).
    pub(crate) sso_key: Mutex<Option<Vec<u8>>>,
    /// Password tries per environment and client, in the last ten minutes ([`password`]).
    pub(crate) password_tries: Mutex<HashMap<password::Client, (i64, u32)>>,
    /// Shells open over HTTP (the dashboard's terminal), by id.
    sessions: Mutex<HashMap<String, Arc<shell::Session>>>,
    /// WebSocket shells open per environment (`env_key`), counted with the HTTP sessions.
    ws_shells: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicUsize>>>,
    /// Each person's execs open in an environment (`shell::PER_PERSON_EXECS`), by environment and
    /// person.
    exec_people: Mutex<HashMap<(String, String), Arc<std::sync::atomic::AtomicUsize>>>,
    /// Open tunnels per environment ([`tunnel::MAX_TUNNELS`]).
    tunnels: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicUsize>>>,
    /// What ends a service's open streams (log follows, its change events, shells, tunnels) when
    /// it goes to another owner ([`Apps::streams_of`], [`Apps::end_streams_of`]).
    streams: Mutex<HashMap<String, CancellationToken>>,
    /// What people hold open here, ended when they're cut off ([`cut_off`]).
    held: Arc<cut_off::Held>,
    /// One at a time per service: a transfer's accept and what follows it, and an environment's
    /// resume ([`Apps::transfer_lock`]).
    transfer_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Counted up when a service changes project: the drainer forgets which project each
    /// service's lines go to ([`drains`]).
    pub(crate) services_moved: std::sync::atomic::AtomicU64,
    pub(crate) client: hyper_util::client::legacy::Client<hyper_util::client::legacy::connect::HttpConnector, axum::body::Body>,
    /// HTTP/2 without TLS (prior knowledge), for h2c apps ([`model::Run::h2c`]).
    pub(crate) client_h2: hyper_util::client::legacy::Client<hyper_util::client::legacy::connect::HttpConnector, axum::body::Body>,
    stop: CancellationToken,
}

/// Where on-call targets are sent ([`AppsConfig::oncall_apis`]).
#[derive(Clone, Debug)]
pub struct OncallApis {
    pub pagerduty_us: String,
    pub pagerduty_eu: String,
    pub opsgenie_us: String,
    pub opsgenie_eu: String,
}

impl Default for OncallApis {
    fn default() -> Self {
        OncallApis {
            pagerduty_us: "https://events.pagerduty.com/v2/enqueue".into(),
            pagerduty_eu: "https://events.eu.pagerduty.com/v2/enqueue".into(),
            opsgenie_us: "https://api.opsgenie.com/v2/alerts".into(),
            opsgenie_eu: "https://api.eu.opsgenie.com/v2/alerts".into(),
        }
    }
}

/// How long after a service went to another owner none of its streams opens
/// ([`Apps::open_stream`]): longer than a request waits between rolld's gate and its handler.
const STREAM_HOLD_MS: i64 = 30_000;

/// Room for `key` among those counted this minute ([`budget::counts::room`]).
pub(crate) fn room_for(seen: &mut HashMap<String, (i64, u32)>, key: &str, minute: i64) {
    budget::counts::room(seen, key, 10_000, |(m, n)| (*m == minute).then_some(u64::from(*n)));
}

pub(crate) fn env_key(service: &str, env: &str) -> String {
    format!("{service}/{env}")
}

/// A hostname label from `s`: lowercase, `[a-z0-9-]`, at most `max`, and never `--`: that's
/// how a deployment's own hostname (`<id>--<slug>`) is told apart, so no environment's slug may
/// look like another's deployment.
fn label(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }) {
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out.truncate(max);
    out.trim_matches('-').to_string()
}

/// The environment's variables' fingerprint (names and values, with what the settings set): a
/// change means the active deployment no longer matches. Settings count by what differs from
/// their defaults, so a setting roll adds later (at its default) moves no service's fingerprint.
/// A closed environment's egress counts too (its instances are made on their network at a
/// deploy): one switched to `roll` needs one while what runs still has the open network. `3:`
/// marks this form; `2:` is the one before egress counted ([`fingerprint_v2`]), and a hash with
/// neither is older still ([`Apps::needs_deploy`]).
/// [`Apps::own_deploy_state`]: the repo and branch a service's own deploy takes its head from,
/// what's live, and the settings' hash it must go live with.
#[derive(Clone, Debug)]
pub struct OwnDeploy {
    pub repo: String,
    pub branch: Option<String>,
    pub active: String,
    pub vars_hash: String,
}

/// The `4:` form, every deployment's since a service's own deploy (docs/mcp.md): its variables,
/// build and run settings, a closed egress, and where it's built from (`source`: its repo and root,
/// an image, a Git URL), so a source moved to another repo is a change to deploy.
fn fingerprint(vars: &[(String, String)], svc: &ServiceRow, egress: &crate::model::Egress) -> String {
    let mut run = set_only(&svc.run, &Run::default());
    if egress.closed()
        && let Value::Object(o) = &mut run
    {
        o.insert("egress".into(), serde_json::to_value(egress).expect("JSON"));
    }
    if let Value::Object(o) = &mut run {
        o.insert("source".into(), serde_json::to_value(&svc.source).expect("JSON"));
    }
    format!("4:{}", fingerprint_of(vars, &set_only(&svc.build, &Build::default()), &run))
}

/// The `3:` form: what deployments made before the source counted were hashed with, so they don't
/// all read as needing a deploy (a source changed since is the next deploy's to carry).
fn fingerprint_v3(vars: &[(String, String)], svc: &ServiceRow, egress: &crate::model::Egress) -> String {
    let mut run = set_only(&svc.run, &Run::default());
    if egress.closed()
        && let Value::Object(o) = &mut run
    {
        o.insert("egress".into(), serde_json::to_value(egress).expect("JSON"));
    }
    format!("3:{}", fingerprint_of(vars, &set_only(&svc.build, &Build::default()), &run))
}

/// The `2:` form: what deployments made before egress counted were hashed with, so they don't
/// all read as needing a deploy (an egress change since is the next deploy's to carry).
fn fingerprint_v2(vars: &[(String, String)], svc: &ServiceRow) -> String {
    format!("2:{}", fingerprint_of(vars, &set_only(&svc.build, &Build::default()), &set_only(&svc.run, &Run::default())))
}

/// `value` as JSON without what equals `default` (objects compared key by key, nested too).
fn set_only<T: serde::Serialize>(value: &T, default: &T) -> Value {
    fn strip(v: &Value, d: &Value) -> Option<Value> {
        match (v, d) {
            (Value::Object(vo), Value::Object(dob)) => {
                let kept: serde_json::Map<String, Value> = vo.iter().filter_map(|(k, x)| strip(x, dob.get(k).unwrap_or(&Value::Null)).map(|x| (k.clone(), x))).collect();
                (!kept.is_empty()).then_some(Value::Object(kept))
            }
            _ if v == d => None,
            _ => Some(v.clone()),
        }
    }
    let (v, d) = (serde_json::to_value(value).expect("JSON"), serde_json::to_value(default).expect("JSON"));
    strip(&v, &d).unwrap_or(Value::Object(Default::default()))
}

fn fingerprint_of(vars: &[(String, String)], build: &Value, run: &Value) -> String {
    let mut h = Sha256::new();
    let mut sorted: Vec<&(String, String)> = vars.iter().collect();
    sorted.sort();
    for (k, v) in sorted {
        h.update(k.as_bytes());
        h.update([0]);
        h.update(v.as_bytes());
        h.update([0]);
    }
    h.update(build.to_string().as_bytes());
    h.update(run.to_string().as_bytes());
    hex(&h.finalize()[..12])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// What makes up an environment's variables, highest precedence last.
/// An environment's `needs_deploy`, worked out: when, at which settings generation, for which
/// active deployment and secrets' digest, and the answer.
type NeedsDeploy = (std::time::Instant, u64, String, Option<String>, bool);

/// A service id looked up by name, as of when (none: no such web service).
type NameLookup = (std::time::Instant, Option<String>);
/// A host's kept answer: when, at which generation, and the service, environment and deployment.
type HostAnswer = (Instant, u64, Option<HostTarget>);

/// What a hostname names: the service, the environment, a deployment's own (`<dep>--<slug>`),
/// and another of the app's ports when it's a custom domain sent there.
pub type HostTarget = (String, String, Option<String>, Option<u16>);

/// Link keys roll secrets didn't delete from a folder ([`Apps::delete_link_keys`]): which, and
/// until when (a change request applied, or why it refused, in words that hold no value).
/// `step_up`: roll secrets asked the person's session to confirm it's them first.
#[derive(Default)]
struct KeysKept {
    names: Vec<String>,
    until: String,
    step_up: Option<String>,
}

/// Another service's values a reference may read: which of them are sealed, and which come from
/// its roll secrets folder (what reading them asks roll secrets for, as that service).
struct ServiceValues {
    id: String,
    values: HashMap<String, String>,
    sealed: BTreeSet<String>,
    folder: BTreeSet<String>,
}

/// An environment's snippets joined for the proxy: before `</head>`, before `</body>`.
fn snippets_of(all: &[model::Snippet]) -> Option<(bytes::Bytes, bytes::Bytes)> {
    let join = |at: model::SnippetAt| bytes::Bytes::from(all.iter().filter(|s| s.at == at).map(|s| s.html.as_str()).collect::<String>());
    (!all.is_empty()).then(|| (join(model::SnippetAt::Head), join(model::SnippetAt::BodyEnd)))
}

/// [`ResolvedVars::secrets_shown`]: roll secrets' keys by folder, and the `roll://` references.
#[derive(Default)]
struct Shown {
    keys: Vec<String>,
    folder: Vec<String>,
    refs: Vec<String>,
    /// Another service's folder keys its references read, by that service's id, and the
    /// variables that read them.
    others: BTreeMap<String, BTreeSet<String>>,
    via: Vec<String>,
}

impl Shown {
    fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.folder.is_empty() && self.refs.is_empty() && self.others.is_empty()
    }

    fn reveal(&self, sensitive: bool) -> integrations::Reveal<'_> {
        integrations::Reveal { keys: &self.keys, folder_keys: &self.folder, refs: &self.refs, sensitive }
    }
}

/// A link that didn't give its variables ([`ResolvedVars::missing`]).
pub struct Missing {
    pub kind: LinkKind,
    pub r#ref: String,
    /// A sentence naming the variables, the link and why.
    pub said: String,
}

#[derive(Default)]
pub struct ResolvedVars {
    pub vars: Vec<(String, String)>,
    pub sources: HashMap<String, &'static str>,
    /// References that named nothing ([`refs`]), as `VAR: service.NAME`: empty, and the deploy
    /// says so.
    pub unresolved: Vec<String>,
    /// `roll://` references that didn't resolve, as `VAR (roll://…): why`: left out, and a deploy
    /// fails on them ([`ResolvedVars::check_refs`]); a listing just shows them unresolved.
    pub refused: Vec<String>,
    /// Links that didn't give their variables (the resource gone or not answering): a deploy
    /// fails on them too. Never what's left out on purpose (a preview's, a kind that can't be
    /// branched, data an environment with its own goes without), nor a link whose variables are
    /// all set some other way.
    pub missing: Vec<Missing>,
    /// Each `roll://` variable's reference: what staleness is judged by (a value's change is the
    /// secrets digest's to say), so a listing and a deploy hash the same.
    pub ref_texts: BTreeMap<String, String>,
    /// Never shown again: the environment's own sealed variables, and references that read one.
    pub sealed: BTreeSet<String>,
    /// Those roll secrets gave (a secret is one whatever its name or tag), and of them those it
    /// says are plain (`SecretVar::plain`: a linked resource's host, port, user or database),
    /// which logs may show but for a URL's password.
    pub from_secrets: BTreeSet<String>,
    pub plain_secrets: BTreeSet<String>,
    /// Of `from_secrets`, those from the service's own folder (`/services/<id>`), not the
    /// environment's root.
    pub in_folder: BTreeSet<String>,
    /// What roll secrets said about the resolve (a closed environment's keys withheld): said in
    /// the environment's log at each deploy.
    pub notices: Vec<String>,
    /// A closed environment's placeholders: each variable's binding (the hosts it's for).
    pub placeholders: BTreeMap<String, String>,
    /// A Postgres link's parts ([`integrations::pg_parts`]): its `DATABASE_URL` says them, so
    /// their arrival isn't a change to deploy.
    pub derived: BTreeSet<String>,
    /// References (`${{ svc.NAME }}`) that read another service's roll secrets folder: each
    /// variable's (service id, key). Showing them is as revealing that key.
    pub reads_folders: BTreeMap<String, Vec<(String, String)>>,
    /// The variables a link gave (apps' own links, roll secrets' keys of a linked resource and
    /// the parts made of one's URL), as they are after the service's own replaced any: what a
    /// view leaves out unless it gives them values of its own ([`crate::views`]).
    pub linked: BTreeSet<String>,
}

impl ResolvedVars {
    /// A deploy's check: every `roll://` reference resolved and every link gave its variables.
    pub fn check_refs(&self) -> Result<()> {
        match self.unread() {
            None => Ok(()),
            Some(u) if u.starts => Err(Error::Conflict(format!("{}. Nothing was put live, and what's live now stays as it is. If the app doesn't need this link any more, unlink it and deploy again", u.why))),
            Some(u) => Err(Error::Conflict(u.why)),
        }
    }

    /// The check of roll's own move of what's live to the same version (a closed environment's
    /// next interception CA): it goes on without a link's variables, where a deploy stops.
    pub(crate) fn check_move(&self) -> Result<()> {
        if self.refused.is_empty() { Ok(()) } else { self.check_refs() }
    }

    /// What of them couldn't be read: references first, since nothing starts without those.
    pub(crate) fn unread(&self) -> Option<live::Unread> {
        let and_more = |n: usize| if n > 1 { format!(" (and {} more)", n - 1) } else { String::new() };
        match (self.refused.first(), self.missing.first()) {
            (Some(r), _) => Some(live::Unread { why: format!("{r} didn't resolve{}", and_more(self.refused.len())), starts: false, once: false }),
            (None, Some(m)) => Some(live::Unread { why: format!("{}{}", m.said, and_more(self.missing.len())), starts: true, once: false }),
            (None, None) => None,
        }
    }
}

impl ResolvedVars {
    /// What its logs never show ([`logs::Redact`]): sealed and sensitive values, a link's
    /// credentials (by their names), and the password in any URL that carries one.
    pub fn secret_values(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (k, v) in &self.vars {
            if self.is_secret(k) {
                out.push(v.clone());
            }
            // A URL's password, as it's written in the URL (percent-encoded) and as it reads.
            if let Some(p) = url::Url::parse(v).ok().and_then(|u| u.password().map(str::to_string)) {
                let decoded = percent_encoding::percent_decode_str(&p).decode_utf8_lossy().into_owned();
                if decoded != p {
                    out.push(decoded);
                }
                out.push(p);
            }
        }
        out
    }

    /// Whether a variable is a secret by what it is: sealed, a roll secrets value that isn't
    /// plain, a link's credential by name, or a URL that carries a password.
    pub fn is_secret(&self, k: &str) -> bool {
        let credential = ["PASSWORD", "SECRET", "TOKEN", "API_KEY", "PRIVATE_KEY", "ACCESS_KEY"].iter().any(|w| k.to_ascii_uppercase().contains(w));
        let source = self.sources.get(k).copied();
        // What roll secrets gave (or a reference that read it), unless the service's own variable
        // took the name since.
        let secret = matches!(source, Some("secret" | "reference")) && self.from_secrets.contains(k);
        self.sealed.contains(k) || (secret && !self.plain_secrets.contains(k)) || (credential && source == Some("link"))
    }

    /// What showing these variables would show of roll secrets': the keys it gave at the
    /// environment's root and in the service's folder, and the `roll://` references read (from a
    /// listing: their text), sealed ones only when `sealed`.
    fn secrets_shown(&self, sealed: bool) -> Shown {
        let mut shown = Shown::default();
        for (k, v) in &self.vars {
            if let Some(reads) = self.reads_folders.get(k) {
                if sealed || !self.sealed.contains(k) {
                    shown.via.push(k.clone());
                    for (id, key) in reads {
                        shown.others.entry(id.clone()).or_default().insert(key.clone());
                    }
                }
                continue;
            }
            // A Postgres URL's parts aren't keys of roll secrets: the URL they come from is asked.
            if self.sources.get(k) != Some(&"secret") || (!sealed && self.sealed.contains(k)) || self.derived.contains(k) {
                continue;
            }
            match (self.ref_texts.contains_key(k), self.in_folder.contains(k)) {
                (true, _) => shown.refs.push(v.clone()),
                (false, true) => shown.folder.push(k.clone()),
                (false, false) => shown.keys.push(k.clone()),
            }
        }
        shown
    }

    /// The variables a closed environment's build may have: none that is a secret
    /// ([`Self::is_secret`]), none that carries a URL password, and none that holds a secret
    /// value of eight characters or more (a reference that copied one).
    pub fn without_secrets(&self) -> Vec<(String, String)> {
        let long: Vec<String> = self.vars.iter().filter(|(k, _)| self.is_secret(k)).map(|(_, v)| v.clone()).filter(|v| v.len() >= 8).collect();
        self.vars
            .iter()
            .filter(|(k, v)| !self.is_secret(k) && url::Url::parse(v).ok().and_then(|u| u.password().map(|_| ())).is_none() && !long.iter().any(|s| v.contains(s.as_str())))
            .cloned()
            .collect()
    }
}

impl Apps {
    pub fn new(cfg: AppsConfig, store: Store, deps: Deps) -> Arc<Apps> {
        let cfg_allow = cfg.allow_private;
        let logs = LogHub::new(deps.objects.clone());
        let (preview_lines, preview_lines_rx) = tokio::sync::mpsc::channel(drains::PREVIEW_BATCHES);
        let (drain_minutes, drain_minutes_rx) = tokio::sync::mpsc::channel(drains::MINUTE_BATCHES);
        Arc::new(Apps {
            cfg,
            store,
            deps,
            logs,
            lives: Mutex::new(HashMap::new()),
            left: Mutex::new(Vec::new()),
            flushing: tokio::sync::Mutex::new(()),
            queues: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
            running_jobs: Mutex::new(HashMap::new()),
            copies: Mutex::default(),
            copy_logins: Mutex::default(),
            fenced: Mutex::default(),
            data_rollbacks: Mutex::default(),
            follows_busy: Mutex::default(),
            follow_retry_at: Mutex::default(),
            running_runs: Mutex::default(),
            hosts: Mutex::default(),
            hosts_gen: Default::default(),
            preview_hosts_seen: Mutex::default(),
            job_slots: Arc::new(tokio::sync::Semaphore::new(jobs::MAX_CONTAINERS)),
            capped: Mutex::new(Default::default()),
            over_allowance: Mutex::new(Default::default()),
            payers: std::sync::OnceLock::new(),
            capped_refresh: tokio::sync::Mutex::new(()),
            notes: std::sync::OnceLock::new(),
            request_log: Default::default(),
            layer_cache: std::sync::OnceLock::new(),
            shares: std::sync::OnceLock::new(),
            link_makers: std::sync::OnceLock::new(),
            preview_router: std::sync::OnceLock::new(),
            dns_writer: std::sync::OnceLock::new(),
            preview_snapshots: std::sync::OnceLock::new(),
            pushes: std::sync::OnceLock::new(),
            github: std::sync::OnceLock::new(),
            mail: std::sync::OnceLock::new(),
            chat: std::sync::OnceLock::new(),
            ssh_keys: std::sync::OnceLock::new(),
            ssh_limits: std::sync::OnceLock::new(),
            gated: std::sync::OnceLock::new(),
            explainer: std::sync::OnceLock::new(),
            ecr_tokens: Mutex::new(HashMap::new()),
            packages: std::sync::OnceLock::new(),
            roll_logins: Mutex::new(HashMap::new()),
            oidc_tokens: Mutex::new(HashMap::new()),
            explain_failed: Mutex::new(HashMap::new()),
            pushers: push::Pushers::default(),
            visitors: std::sync::OnceLock::new(),
            cut_offs: std::sync::OnceLock::new(),
            service_grants: std::sync::OnceLock::new(),
            visitor_sign_in: std::sync::OnceLock::new(),
            oidc: std::sync::OnceLock::new(),
            oidc_keys: Arc::default(),
            drain_done: Arc::new(Mutex::new(Vec::new())),
            drains_dirty: Mutex::new(Default::default()),
            preview_lines,
            preview_lines_rx: Mutex::new(Some(preview_lines_rx)),
            drain_minutes,
            drain_minutes_rx: Mutex::new(Some(drain_minutes_rx)),
            drain_minutes_for: Default::default(),
            status_cache: Default::default(),
            status_swept: std::sync::atomic::AtomicI64::new(0),
            logs_expired: std::sync::atomic::AtomicI64::new(0),
            intercept_cas: Mutex::new(HashMap::new()),
            intercept_pending: Mutex::new(HashMap::new()),
            intercept_renewing: Mutex::new(HashMap::new()),
            ci_failing: Mutex::new(HashMap::new()),
            intercept_stale: Mutex::new(Default::default()),
            viewed_templates: Mutex::new(HashMap::new()),
            seed_locks: Mutex::new(HashMap::new()),
            peer_status: Mutex::new(HashMap::new()),
            peer_locks: Mutex::new(HashMap::new()),
            peer_backoff: Mutex::new(HashMap::new()),
            viewed_touched: Mutex::new(HashMap::new()),
            intercepts_checked: std::sync::atomic::AtomicI64::new(0),
            access: Mutex::new(HashMap::new()),
            access_gen: std::sync::atomic::AtomicU64::new(0),
            visits: Mutex::new(HashMap::new()),
            visit_denials: Mutex::new(HashMap::new()),
            vitals_seen: Mutex::new(HashMap::new()),
            csp_seen: Mutex::new(HashMap::new()),
            events_seen: Mutex::new(HashMap::new()),
            forms_seen: Mutex::new(HashMap::new()),
            check_states: Mutex::new(HashMap::new()),
            check_tokens: Mutex::new(HashMap::new()),
            checker_images: Mutex::new(std::collections::HashSet::new()),
            check_failures: Mutex::new(HashMap::new()),
            check_metrics: Mutex::new(HashMap::new()),
            preview_check_runs: Mutex::new(HashMap::new()),
            rescanning: Default::default(),
            rescan_looked: Default::default(),
            errors_seen: Mutex::new(HashMap::new()),
            rollout_waits: Mutex::new(HashMap::new()),
            calling: Mutex::new(std::collections::HashSet::new()),
            cycling: Mutex::new(HashMap::new()),
            needs: Mutex::new(HashMap::new()),
            settings_gen: std::sync::atomic::AtomicU64::new(0),
            changes: tokio::sync::broadcast::channel(256).0,
            backing_up: std::sync::atomic::AtomicBool::new(false),
            watching: std::sync::atomic::AtomicBool::new(false),
            watching_bases: std::sync::atomic::AtomicBool::new(false),
            watching_secrets: std::sync::atomic::AtomicBool::new(false),
            secret_watches: Mutex::new(std::collections::HashSet::new()),
            scaling: std::sync::atomic::AtomicBool::new(false),
            sampling_flows: std::sync::atomic::AtomicBool::new(false),
            responses: resp_cache::ResponseCache::default(),
            images: images::ImageCache::default(),
            sites: Mutex::new(HashMap::new()),
            earlier_sites: Mutex::new(HashMap::new()),
            skew: Mutex::new(HashMap::new()),
            config_waiters: Mutex::new(HashMap::new()),
            otlp_reads: Arc::new(tokio::sync::Semaphore::new(public::otlp_reads())),
            otlp_env_reads: Mutex::new(HashMap::new()),
            otlp_project_sends: Mutex::new(HashMap::new()),
            profile_rate: Mutex::new(HashMap::new()),
            profile_stored: Mutex::new(HashMap::new()),
            profile_merges: tokio::sync::Semaphore::new(profiles::MERGES),
            site_loads: Mutex::new(HashMap::new()),
            service_names: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            ws_shells: Mutex::new(HashMap::new()),
            exec_people: Mutex::new(HashMap::new()),
            tunnels: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            held: Default::default(),
            transfer_locks: Mutex::new(HashMap::new()),
            services_moved: Default::default(),
            notify_client: net::client(cfg_allow, Duration::from_secs(10)),
            site_proxy_client: net::client(cfg_allow, Duration::from_secs(30)),
            scrape_client: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().timeout(Duration::from_secs(10)).build().expect("a client"),
            scrape_errors: Mutex::new(Default::default()),
            edge_key: Mutex::new(None),
            edge_noted: Mutex::new(Default::default()),
            bots_verified: Default::default(),
            visitor_keys: Mutex::new(HashMap::new()),
            visitor_tokens: Mutex::new(HashMap::new()),
            sso_key: Mutex::new(None),
            password_tries: Mutex::new(HashMap::new()),
            looping: Mutex::new(std::collections::HashSet::new()),
            metric_streaks: Mutex::new(std::collections::HashMap::new()),
            client: hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(30)).build_http(),
            client_h2: hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(30)).http2_only(true).build_http(),
            stop: CancellationToken::new(),
        })
    }

    /// Run a store call off the async runtime (it blocks on its database). Inside a change's
    /// [`Apps::audit_scope`], its first write commits the change's audit entries.
    pub async fn db<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Store) -> Result<T> + Send + 'static) -> Result<T> {
        let this = self.clone();
        let Some(p) = AUDIT.try_with(|p| p.clone()).ok().filter(|p| !p.written()) else {
            return tokio::task::spawn_blocking(move || f(&this.store)).await.map_err(|e| Error::Internal(e.to_string()))?;
        };
        let q = p.clone();
        let out = tokio::task::spawn_blocking(move || f(&this.store.audited(&q))).await.map_err(|e| Error::Internal(e.to_string()));
        if p.written() && p.deferred_id().is_none() {
            self.audit_written(&p.written_entries());
        }
        out?
    }

    pub fn owns(&self, service: &str) -> bool {
        self.deps.cluster.owns(&lease_key(service))
    }

    /// The service's stay on this node, taken as work of it starts: [`Apps::still_here`] tells
    /// from it whether another node may have had the service since.
    pub(crate) fn stay(&self, service: &str) -> Option<u64> {
        self.deps.cluster.tenure(&lease_key(service))
    }

    /// Whether this node has had the service all along since `stay`. If not, whoever has it now
    /// decides what becomes of the work begun then.
    pub(crate) fn still_here(&self, service: &str, stay: Option<u64>) -> bool {
        stay.is_some() && self.stay(service) == stay
    }

    /// The epoch of this node's lease on the service, which fences its switches; None where epochs
    /// don't outlive the process (a single node's: a fence kept in the store would then refuse
    /// every later switch). A node whose lease lapsed has none: it isn't the owner any more.
    pub(crate) fn fencing_epoch(&self, service: &str) -> Result<Option<i64>> {
        let c = &self.deps.cluster;
        if c.backend_name() == "memory" && !self.cfg.epochs_kept {
            return Ok(None);
        }
        c.epoch(&lease_key(service)).map(Some).ok_or_else(|| Error::Unavailable("this node no longer holds the service; the node that took it over deploys".into()))
    }

    /// Before an owner reads what it acts on: a switch that an earlier owner sent has landed by
    /// then, or never does. Once a stay.
    pub(crate) async fn fence(self: &Arc<Self>, service: &str) -> Result<()> {
        let stay = self.stay(service);
        let Some(epoch) = self.fencing_epoch(service)? else { return Ok(()) };
        if stay.is_some() && self.fenced.lock().get(service).copied() == stay {
            return Ok(());
        }
        let sid = service.to_string();
        if !self.db(move |s| s.raise_fence(&sid, epoch)).await? {
            return Err(Error::Unavailable("the service is another node's; try again in a moment".into()));
        }
        // (Only for the stay whose epoch it was.)
        if let Some(n) = stay.filter(|_| self.still_here(service, stay)) {
            self.fenced.lock().insert(service.to_string(), n);
        }
        Ok(())
    }

    /// How a job or a cron run that ran here since `stay` is stored as ended, asked once it's out
    /// of `running_jobs`/`running_runs`. None: nothing is stored, as the service is another
    /// node's now and what it found running is that node's to end ([`Apps::resume_service`]).
    /// One that finished well did so whoever has the service. Stopped because the service left,
    /// then back here before anybody else ended it: that failed, nobody canceled it.
    pub(crate) fn end_of(&self, service: &str, stay: Option<u64>, status: crate::model::RunStatus) -> Option<crate::model::RunStatus> {
        use crate::model::RunStatus;
        match status {
            RunStatus::Succeeded => Some(status),
            _ if !self.owns(service) => None,
            RunStatus::Canceled if !self.still_here(service, stay) => Some(RunStatus::Failed),
            _ => Some(status),
        }
    }

    // ── services ──

    fn project_name(&self, project: &str) -> Result<String> {
        match &self.deps.workspace {
            Some(ws) => match ws.get(roll_workspace::Scope::All, project) {
                Ok(p) => Ok(p.name),
                Err(roll_workspace::Error::NotFound(_)) => Err(Error::BadRequest(format!("no project {project}"))),
                Err(e) => Err(workspace_failed(e)),
            },
            None => Ok(project.strip_prefix("prj_").unwrap_or(project).to_string()),
        }
    }

    /// `actor`: who asked (the first deployment's).
    /// A source's shape, and a Git URL's address against this node's private-address rule.
    fn check_source(&self, source: &Source) -> Result<()> {
        source.check_for(self.roll_registry_host().as_deref())?;
        if let Source::Git { url, .. } = source {
            git_source::check_url(url, self.cfg.allow_private).map_err(Error::BadRequest)?;
            // roll code's own repository by its Git URL: a second way to deploy it, without roll's
            // checks and unseen by roll MCP's flow guard (`Store::deploys_publicly` reads
            // `source.repo`; review 35, finding 2). `source.repo` is the way.
            if self.is_own_host(url) {
                return Err(Error::BadRequest("source.url is a repository on roll code here: use source.repo (\"owner/name\"), which deploys each landing and runs the repo's checks".into()));
            }
        }
        Ok(())
    }

    /// Whether a URL's host is this roll's own: its API's, its dashboard's or roll code's Git
    /// address (`Sources::git_base`). Hosts are compared as names (lowercase, IDNA-mapped by
    /// `url`, a trailing dot dropped: `roll.sh.` is `roll.sh`), without their ports: any port of
    /// roll's own host is roll's.
    fn is_own_host(&self, url: &str) -> bool {
        let host = |u: &str| url::Url::parse(u).ok().and_then(|u| u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()));
        let Some(h) = host(url) else { return false };
        let git = self.deps.sources.as_ref().and_then(|s| s.git_base());
        [self.cfg.api_url.as_deref(), self.cfg.web_url.as_deref(), git.as_deref()].into_iter().flatten().any(|own| host(own).as_deref() == Some(h.as_str()))
    }

    /// `who`: whoever asks, and whether they may deploy production in the project (`deploys`),
    /// for the `roll://` references in `variables` (bound to them, as `PATCH …/variables` binds
    /// them).
    pub async fn create_service(self: &Arc<Self>, body: Value, actor: Option<String>, who: Option<integrations::Asker<'_>>, deploys: bool) -> Result<Service> {
        let o = body.as_object().ok_or_else(|| Error::BadRequest("the body is an object".into()))?;
        only_fields(o, &["project", "name", "source", "build", "run", "variables", "sealed", "registry", "git_login", "links", "branch", "template", "x", "y"])?;
        let project = o.get("project").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("project is a workspace project id".into()))?.to_string();
        let name = o.get("name").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("name is required".into()))?.to_string();
        check_name("a service name", &name)?;
        // A template (MySQL, MongoDB, RabbitMQ) fills in the image, run settings and variables the request leaves out.
        let template = match o.get("template") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) => Some(template::Template::parse(t)?),
            Some(_) => return Err(Error::BadRequest(format!("template is a template's name ({})", apps_build::templates::TEMPLATES.join(", ")))),
        };
        let source: Source = match (o.get("source").filter(|s| !s.is_null()), template) {
            (None, Some(t)) => Source::Image { image: t.image().into() },
            (s, _) => serde_json::from_value(s.cloned().ok_or_else(|| Error::BadRequest("source is required".into()))?).map_err(|e| Error::BadRequest(format!("source: {e}")))?,
        };
        if template.is_some() && !matches!(source, Source::Image { .. }) {
            return Err(Error::BadRequest("a template's service runs an image: its source is an image or left out".into()));
        }
        self.check_source(&source)?;
        let build: Build = merge(&Build::default(), o.get("build"), "build")?;
        build.check()?;
        function::check_settings(&source, &build)?;
        let run = match template {
            Some(t) => Run::default().merged(Some(&t.run()))?.merged(o.get("run"))?,
            None => Run::default().merged(o.get("run"))?,
        };
        if let Some(t) = template {
            t.check_run(&name, &run)?;
        }
        self.cfg.check_run(&run)?;
        self.check_release_after(&project, None, &name, &run).await?;
        // Production's variables, set before its first deploy (an app that needs DATABASE_URL
        // shouldn't crash-loop first): checked now, before anything is made.
        let variables = match o.get("variables") {
            None | Some(Value::Null) => None,
            Some(Value::Object(m)) => {
                for (k, v) in m {
                    check_var_name(k)?;
                    if !v.is_string() {
                        return Err(Error::BadRequest(format!("variables.{k} is a string")));
                    }
                }
                Some(Value::Object(m.clone()))
            }
            Some(_) => return Err(Error::BadRequest("variables is an object of names to values".into())),
        };
        // A template's generated ones, under any the request gives, all sealed.
        let made = template.map(|t| t.variables()).unwrap_or_default();
        let variables = match made.is_empty() {
            true => variables,
            false => {
                let mut m = variables.and_then(|v| v.as_object().cloned()).unwrap_or_default();
                for (k, v) in &made {
                    m.entry(*k).or_insert(json!(v));
                }
                Some(Value::Object(m))
            }
        };
        // Which of them are sealed from the start (a template's generated secrets).
        let mut sealed: Vec<Value> = match o.get("sealed") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) if a.iter().all(|n| n.as_str().is_some_and(|n| variables.as_ref().is_some_and(|v| v.get(n).is_some()))) => a.clone(),
            Some(_) => return Err(Error::BadRequest("sealed is an array of names in variables".into())),
        };
        for (k, _) in &made {
            if !sealed.contains(&json!(k)) {
                sealed.push(json!(k));
            }
        }
        // The project's databases (and other resources) to link before the first deploy:
        // `[{kind, ref, prefix?}]`, `PUT …/links/{kind}/{ref}`'s.
        let links: Vec<(String, String, Value)> = match o.get("links") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) if a.len() <= 20 => a
                .iter()
                .map(|l| {
                    let kind = l["kind"].as_str().ok_or_else(|| Error::BadRequest("links[].kind is required".into()))?;
                    let r = l["ref"].as_str().ok_or_else(|| Error::BadRequest("links[].ref is required".into()))?;
                    Ok((kind.to_string(), r.to_string(), json!({ "prefix": l.get("prefix").cloned().unwrap_or(Value::Null) })))
                })
                .collect::<Result<_>>()?,
            Some(_) => return Err(Error::BadRequest("links is a list of at most 20 {kind, ref, prefix?}".into())),
        };
        // A private image's login, before its first pull (`PUT …/registry`'s body).
        let registry = match o.get("registry") {
            None | Some(Value::Null) => None,
            Some(r @ Value::Object(_)) if matches!(source, Source::Image { .. }) => Some(r.clone()),
            Some(Value::Object(_)) => return Err(Error::BadRequest("registry is for an image source".into())),
            Some(_) => return Err(Error::BadRequest("registry is {username, password, server?}".into())),
        };
        // A private repository's login, for the branch check below and every fetch after
        // (`PUT …/git-login`'s body).
        let git_login = match o.get("git_login") {
            None | Some(Value::Null) => None,
            Some(g @ Value::Object(m)) if matches!(source, Source::Git { .. }) => {
                // Checked as `PUT …/git-login` checks it, before anything is sent with it.
                let ok = |k: &str, max: usize| m.get(k).and_then(Value::as_str).filter(|v| !v.is_empty() && v.len() <= max && !v.contains(['\0', '\n', '\r']));
                match (ok("username", 200), ok("password", 4096)) {
                    (Some(u), Some(p)) if m.len() == 2 => Some((g.clone(), (u.to_string(), p.to_string()))),
                    _ => return Err(Error::BadRequest("git_login is {username, password}, each on one line (1–200 and 1–4096 characters)".into())),
                }
            }
            Some(Value::Object(_)) => return Err(Error::BadRequest("git_login is for a Git URL source".into())),
            Some(_) => return Err(Error::BadRequest("git_login is {username, password}".into())),
        };
        let (x, y) = (o.get("x").and_then(Value::as_f64), o.get("y").and_then(Value::as_f64));
        // A paused project makes nothing new (its first deploy would be refused anyway).
        let (p, month) = (project.clone(), crate::spend::month_of(code_sql::now_ms()).0);
        if self.db(move |s| s.project_capped(&p, month)).await? {
            return Err(Error::Refused(Code::SpendLimit, "this project reached its spending limit for the month: raise the limit to add services".into()));
        }
        self.refuse_over_allowance(&project).await?;
        let this = self.clone();
        let pname = {
            let p = project.clone();
            tokio::task::spawn_blocking(move || this.project_name(&p)).await.map_err(|e| Error::Internal(e.to_string()))??
        };
        // A repo's production environment follows its default branch, or the one named (its
        // first deploy is that branch's head, not the default's).
        let named = match o.get("branch") {
            None | Some(Value::Null) => None,
            Some(Value::String(b)) if matches!(source, Source::Repo { .. } | Source::Git { .. }) && !b.is_empty() && b.len() <= 255 => Some(b.clone()),
            Some(_) => return Err(Error::BadRequest("branch is a repo or Git source's branch name".into())),
        };
        let mut await_connection = false;
        let branch = match (&source, &self.deps.sources) {
            (Source::Repo { repo, .. }, Some(src)) => {
                let _ = src.resolve(repo, named.as_deref()).await.map_err(|e| Error::BadRequest(format!("repo {repo}: {e}")))?;
                Some(match named {
                    Some(b) => b,
                    None => self.default_branch(repo).await,
                })
            }
            (Source::Repo { repo, .. }, None) => return Err(Error::BadRequest(format!("roll code isn't on this node, so {repo} can't be a source"))),
            // A Git URL's branch must exist now (its default when none is named), as a repo's must.
            (Source::Git { url, .. }, _) => {
                let remote = git_source::Remote::new(self.cfg.allow_private, url, git_login.as_ref().map(|(_, l)| l.clone()));
                match git_source::head(&remote, named.as_deref()).await {
                    Ok((_, b)) => Some(b),
                    // A private repository on roll's GitHub App's host: made without its first
                    // deploy, to be connected to the App (the operator's) or given a login. The
                    // App isn't asked here: whether it sees a repository is no tenant's to learn.
                    Err(_) if git_login.is_none() && self.github.get().and_then(|a| a.host()).is_some_and(|h| git_host(url).as_ref() == Some(&h)) => {
                        await_connection = true;
                        Some(named.clone().unwrap_or_else(|| "main".into()))
                    }
                    Err(e) => return Err(Error::BadRequest(format!("{url}: {e}"))),
                }
            }
            _ => None,
        };
        let row = ServiceRow { id: new_id("svc"), project: project.clone(), name: name.clone(), source: source.clone(), build, run, created_at: self.store.now()?, template: template.map(|t| t.name().to_string()) };
        let r = row.clone();
        self.db(move |s| s.create_service(&r)).await?;
        self.drains_wanted().await;
        if let Err(e) = self.place_service(&row.id, &project, (x.unwrap_or(0.0), y.unwrap_or(0.0))).await {
            let _ = self.purge_service(&row.id, integrations::Deleter::Nobody, None).await;
            return Err(e);
        }
        self.ensure_environment(&row, PRODUCTION, Some(branch.as_deref()), Some(false), &pname).await?;
        if let Some(set) = variables {
            self.change_variables(&row.id, PRODUCTION, json!({ "set": set, "seal": sealed }), who, deploys).await?;
        }
        for (kind, r, body) in links {
            // A link that doesn't check out makes no service: nothing to clean up by hand.
            if let Err(e) = self.put_link(&row.id, &kind, &r, body, None).await {
                let _ = self.purge_service(&row.id, integrations::Deleter::Nobody, None).await;
                return Err(e);
            }
        }
        if let Some(r) = registry
            && let Err(e) = self.put_registry(&row.id, r, None).await
        {
            // A login that doesn't check out makes no service: nothing to clean up by hand.
            let _ = self.purge_service(&row.id, integrations::Deleter::Nobody, None).await;
            return Err(e);
        }
        // The last step that can refuse the service: its login's entry commits with it, so it's
        // only ever a kept service's.
        if let Some((g, _)) = git_login
            && let Err(e) = self.put_git_login(&row.id, g, None, Some(Audit::service("git_login.set", &row.id, "", actor.clone(), json!({})))).await
        {
            let _ = self.purge_service(&row.id, integrations::Deleter::Nobody, None).await;
            return Err(e);
        }
        // The project's owner hears what needs someone from its first service on.
        self.offer_email(&row.project).await;
        // A repo, a Git URL or an image deploys at once; an upload waits for `roll up`, a private
        // repository on the GitHub App's host for its connection or login.
        if !matches!(source, Source::Upload { .. }) && !await_connection {
            // Its branch's head, as a landing's deploy is: whichever of the two comes second
            // answers the first's deployment.
            self.deploy_as(&row.id, PRODUCTION, json!({}), By { trigger: Trigger::Api, actor: actor.clone() }, None, None, true).await?;
        }
        self.service(&row.id).await
    }

    /// Puts a service on its project's canvas, at `spot` or, for (0, 0), where there's room. An error
    /// only when the project was deleted meanwhile: the service would run where nobody finds it, so
    /// whoever asked takes it back. (Placed in time, it stops the delete: `Workspace::delete`.)
    async fn place_service(&self, id: &str, project: &str, spot: (f64, f64)) -> Result<()> {
        use roll_workspace::{Kind, Scope};
        let Some(ws) = self.deps.workspace.clone() else { return Ok(()) };
        let (sid, p) = (id.to_string(), project.to_string());
        let placed = tokio::task::spawn_blocking(move || {
            let (x, y) = if spot == (0.0, 0.0) { free_spot(&ws, &p) } else { spot };
            ws.place(Scope::All, &p, Kind::Service, &sid, x, y).map_err(|e| (e, matches!(ws.get(Scope::All, &p), Err(roll_workspace::Error::NotFound(_)))))
        })
        .await;
        match placed {
            Ok(Err((_, true))) => return Err(Error::BadRequest(format!("project {project} was deleted meanwhile"))),
            Ok(Err((e, false))) => tracing::warn!(service = %id, error = %e, "apps: couldn't place the service on its project's canvas"),
            _ => {}
        }
        Ok(())
    }

    async fn default_branch(&self, repo: &str) -> String {
        match &self.deps.sources {
            Some(s) => s.default_branch(repo).await.unwrap_or_else(|_| "main".into()),
            None => "main".into(),
        }
    }

    async fn ensure_environment(self: &Arc<Self>, svc: &ServiceRow, env: &str, branch: Option<Option<&str>>, ephemeral: Option<bool>, project_name: &str) -> Result<EnvRow> {
        self.ensure_environment_as(svc, env, branch, ephemeral, project_name, false).await
    }

    /// [`Apps::ensure_environment`]; `mark`: a template preview made for the previews that link
    /// it ([`template_previews::MADE`], written in the same write). A new template preview is
    /// counted against the project's cap and the node's in that write too.
    pub(crate) async fn ensure_environment_as(self: &Arc<Self>, svc: &ServiceRow, env: &str, branch: Option<Option<&str>>, ephemeral: Option<bool>, project_name: &str, mark: bool) -> Result<EnvRow> {
        check_name("an environment name", env)?;
        // `<service>-<project>[-<env>]`, the project left out when it has the service's name
        // (`roll up` names both after the directory: `web`, not `web-web`).
        let who = if label(project_name, 56) == svc.name { svc.name.clone() } else { format!("{}-{}", svc.name, project_name) };
        let base = if env == PRODUCTION { who } else { format!("{who}-{env}") };
        let base = label(&base, 56);
        let mut slugs = vec![base.clone()];
        for _ in 0..4 {
            slugs.push(format!("{base}-{}", random(4)));
        }
        let (id, env_s, branch) = (svc.id.clone(), env.to_string(), branch.map(|b| b.map(str::to_string)));
        let ports = self.cfg.ports;
        let (sid, e) = (svc.id.clone(), env.to_string());
        let new = self.db(move |s| s.environment_if(&sid, &e)).await?.is_none();
        // A new environment never starts on an earlier one's files: a volume of its name left
        // behind (its delete couldn't remove it: something still mounted it, or Docker failed)
        // goes first, and while it can't, the environment isn't made.
        if new {
            match self.deps.runtime.remove_volume(&volume_name(&svc.id, env)).await {
                Ok(false) => {}
                Ok(true) => {
                    tracing::warn!(service = %svc.id, env, "apps: an earlier environment's volume was still there: removed before this one was made");
                    self.logs.sink(format!("env:{}/{env}", svc.id), crate::logs::Stream::System).line("an earlier environment of this name left its volume: removed before this one was made");
                }
                Err(err) => {
                    tracing::warn!(service = %svc.id, env, error = %format!("{err:#}"), "apps: an environment isn't made over an earlier one's volume");
                    return Err(Error::Conflict(format!("{env}'s earlier volume is still there and couldn't be removed ({err:#}): the environment isn't made over its files; try again")));
                }
            }
        }
        let cap = (svc.template.is_some() && ephemeral == Some(true)).then(|| crate::store::PreviewCap { project: svc.project.clone(), cap: self.cfg.template_previews, node: self.cfg.template_previews_node, mark });
        let mut row = self.db(move |s| s.put_environment_capped(&id, &env_s, branch.as_ref().map(|b| b.as_deref()), ephemeral, &slugs, ports, cap.as_ref())).await?;
        // A roll code repo's production takes a push once its checks pass. A repo with no checks
        // has nothing to wait for, so its pushes deploy at once.
        if new && !row.ephemeral && env == PRODUCTION && matches!(svc.source, Source::Repo { .. }) {
            let (sid, e) = (svc.id.clone(), env.to_string());
            self.db(move |s| s.set_wait_for_ci(&sid, &e, true)).await?;
            row.wait_for_ci = true;
        }
        // A new environment's secrets have somewhere to go (best effort: none is no secrets).
        if new && !row.ephemeral
            && let Err(err) = self.deps.secrets.ensure(&svc.project, env).await
        {
            tracing::warn!(service = %svc.id, env, error = %err, "apps: roll secrets has no environment for it yet");
        }
        // A template's preview: passwords of its own, never the base's (made again by the next
        // PUT when they couldn't be). A new lasting environment of a template: its own, before
        // anything deploys it, as production's are (a deploy without them is skipped).
        if row.ephemeral {
            self.template_preview_own(svc, &row).await?;
        } else if new && env != PRODUCTION {
            self.template_env_own(svc, &row).await?;
        }
        Ok(row)
    }

    pub async fn services(self: &Arc<Self>, project: Option<String>) -> Result<Vec<Service>> {
        let rows = self.db(move |s| s.services(project.as_deref())).await?;
        self.views(rows).await
    }

    /// `GET /v1/apps/services?limit=&after=`: a page of [`Apps::services`] in the same order,
    /// at most `limit` (1–500) after the service `after`, and the `after` of the page that
    /// follows (none: this is the last).
    ///
    /// A `grant` (a scoped token's request) pages over the services it may read and nothing else:
    /// each row is asked of it as rolld's gate asks a list's items (read on the service, in its
    /// project), before the page is cut. So the cursor is always a service the grant reads, a
    /// page says nothing of the rows between, and views are built only for what's answered. The
    /// gate still filters the answer after.
    pub async fn services_page(self: &Arc<Self>, project: Option<String>, after: Option<String>, limit: usize, grants: [Option<&roll_auth::Grant>; 2]) -> Result<(Vec<Service>, Option<String>)> {
        let limit = limit.clamp(1, MAX_SERVICES_PAGE);
        // One more than asked: whether anything follows, without a count.
        let grants: Vec<roll_auth::Grant> = grants.into_iter().flatten().cloned().collect();
        let mut rows = match grants.is_empty() {
            true => self.db(move |s| s.services_page(project.as_deref(), after.as_deref(), limit + 1)).await?,
            false => {
                self.db(move |s| {
                    let reads = |r: &ServiceRow| {
                        let on = roll_auth::scope::Resource { product: "apps".into(), id: Some(r.id.clone()), project: Some(r.project.clone()), ..Default::default() };
                        grants.iter().all(|g| g.allows(&on, roll_auth::scope::Action::Read) == roll_auth::scope::Outcome::Allow)
                    };
                    // A cursor it can't read is one it was never given: as a service that isn't
                    // there, so `after` doesn't tell which ids exist.
                    if let Some(a) = after.as_deref()
                        && !s.service_any(a).is_ok_and(|(r, _)| reads(&r))
                    {
                        return Err(Error::BadRequest(format!("after names no service ({a}): start from the first page")));
                    }
                    let (mut kept, mut after) = (Vec::new(), after);
                    loop {
                        let batch = s.services_page(project.as_deref(), after.as_deref(), SERVICES_SCAN)?;
                        let end = batch.len() < SERVICES_SCAN;
                        if let Some(last) = batch.last() {
                            after = Some(last.id.clone());
                        }
                        kept.extend(batch.into_iter().filter(|r| reads(r)));
                        if end || kept.len() > limit {
                            return Ok(kept);
                        }
                    }
                })
                .await?
            }
        };
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = more.then(|| rows.last().map(|r| r.id.clone())).flatten();
        Ok((self.views(rows).await?, next))
    }

    pub async fn service(self: &Arc<Self>, id: &str) -> Result<Service> {
        let id = id.to_string();
        let row = self.db(move |s| s.service(&id)).await?;
        self.view(row).await
    }

    async fn view(self: &Arc<Self>, r: ServiceRow) -> Result<Service> {
        Ok(self.views(vec![r]).await?.pop().expect("a view per row"))
    }

    /// Services as they're answered: their environments, deployments, logins and links read a
    /// table at a time for all of them ([`Store::service_parts`]), in one trip to the store.
    async fn views(self: &Arc<Self>, rows: Vec<ServiceRow>) -> Result<Vec<Service>> {
        let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
        let mut parts = self.db(move |s| s.service_parts(&ids)).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let mut summaries = Vec::new();
            for e in parts.environments.remove(&r.id).unwrap_or_default() {
                let latest = parts.latest.remove(&(e.service.clone(), e.name.clone()));
                let active = e.active.as_ref().and_then(|a| parts.active.remove(a));
                summaries.push(self.summarize(&e, Some(&r), latest, active).await?);
            }
            let (registry, git_login, github) = (parts.registry.remove(&r.id), parts.git_login.remove(&r.id), parts.github.remove(&r.id));
            let links = parts.links.remove(&r.id).unwrap_or_default();
            out.push(Service { id: r.id, project: r.project, name: r.name, source: r.source, build: r.build, run: r.run, template: r.template, registry, git_login, github, links, created_at: r.created_at, environments: summaries });
        }
        Ok(out)
    }

    /// `PUT …/registry`: the login a service's image pulls with. `server` defaults to the image's
    /// registry (Docker Hub when it names none).
    pub async fn put_registry(self: &Arc<Self>, service: &str, body: Value, audit: Option<Audit>) -> Result<Service> {
        let o = body.as_object().cloned().unwrap_or_default();
        let ecr = o.get("kind").and_then(Value::as_str) == Some("ecr");
        let fields: &[&str] = if ecr { &["kind", "access_key_id", "secret_access_key", "region"] } else { &["kind", "server", "username", "password"] };
        only_fields(&o, fields)?;
        if o.get("kind").is_some_and(|k| !matches!(k.as_str(), Some("basic" | "ecr"))) {
            return Err(Error::BadRequest("kind is basic (a username and password) or ecr (an AWS access key)".into()));
        }
        let text = |k: &str, max: usize| -> Result<Option<String>> {
            match o.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(v)) if !v.is_empty() && v.len() <= max && !v.contains('\0') => Ok(Some(v.clone())),
                _ => Err(Error::BadRequest(format!("{k} is 1–{max} characters"))),
            }
        };
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let Source::Image { image } = &svc.source else { return Err(Error::Conflict("only an image source pulls from a registry".into())) };
        if ecr {
            // An access key, exchanged for ECR's 12-hour token at each pull that needs a fresh
            // one: a login that never expires on roll's side (Render's ECR credentials).
            let host = registry_host(image).unwrap_or("");
            let Some(from_host) = crate::model::ecr_region(host) else { return Err(Error::BadRequest(format!("{image} isn't in an ECR registry (<account>.dkr.ecr.<region>.amazonaws.com)"))) };
            let key_ok = |v: &str| (16..=128).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            let (Some(key), Some(secret)) = (text("access_key_id", 128)?.filter(|k| key_ok(k)), text("secret_access_key", 128)?) else {
                return Err(Error::BadRequest("an ecr login is {kind: \"ecr\", access_key_id, secret_access_key, region?}".into()));
            };
            let region = text("region", 32)?.unwrap_or_else(|| from_host.to_string());
            if region != from_host {
                return Err(Error::BadRequest(format!("region {region} isn't {from_host}, the registry's")));
            }
            let (sid, server) = (service.to_string(), host.to_string());
            let audit = audit.map(|a| a.with("server", &server));
            self.audited(audit, move |s| s.set_registry(&sid, &server, &key, &secret, Some(&region))).await?;
            self.ecr_tokens.lock().remove(service);
            let login = self.pull_login(service, image).await?;
            self.registry_changed(service, login.as_ref()).await;
            return self.service(service).await;
        }
        let (username, password) = (text("username", 200)?, text("password", 4096)?);
        let (Some(username), Some(password)) = (username, password) else { return Err(Error::BadRequest("username and password are required".into())) };
        // A login goes only to the registry the image is pulled from (deploys check it again).
        let server = match text("server", 255)? {
            Some(s) if registry_key(&s) == image_registry(image) => s,
            Some(s) => return Err(Error::BadRequest(format!("server {s} isn't {}, the registry source.image is pulled from", image_registry(image)))),
            None => registry_host(image).map(str::to_string).unwrap_or_else(|| "https://index.docker.io/v1/".into()),
        };
        let sid = service.to_string();
        let login = crate::runtime::RegistryLogin { server: server.clone(), username: username.clone(), password: password.clone() };
        let audit = audit.map(|a| a.with("server", &server));
        self.audited(audit, move |s| s.set_registry(&sid, &server, &username, &password, None)).await?;
        self.ecr_tokens.lock().remove(service);
        // Wakes and new instances pull with it from now on, not at the next deploy.
        self.registry_changed(service, Some(&login)).await;
        self.service(service).await
    }

    /// `PUT …/git-login`: the login a Git URL service's private repository is fetched with (a
    /// deploy token, app password or access token as `password`), sent only to the source URL's
    /// host. The URL itself stays without credentials.
    /// `who`: who sets it (a `roll://` secret is bound to them).
    pub async fn put_git_login(self: &Arc<Self>, service: &str, body: Value, who: Option<crate::integrations::Asker<'_>>, audit: Option<Audit>) -> Result<Service> {
        let o = body.as_object().cloned().unwrap_or_default();
        only_fields(&o, &["username", "password", "secret"])?;
        let text = |k: &str, max: usize| -> Result<String> {
            match o.get(k) {
                Some(Value::String(v)) if !v.is_empty() && v.len() <= max && !v.contains(['\0', '\n', '\r']) => Ok(v.clone()),
                _ => Err(Error::BadRequest(format!("{k} is 1–{max} characters on one line"))),
            }
        };
        let username = text("username", 200)?;
        // The password itself (sealed here), or the name of the project's secret that holds it,
        // read at each fetch (a rotated token just works; roll secrets audits the read).
        let (password, secret) = match (o.contains_key("password"), o.contains_key("secret")) {
            (true, false) => (text("password", 4096)?, None),
            (false, true) => {
                let name = text("secret", 512)?;
                // A key's name in production's root, or a reference (`roll://production/git/TOKEN`).
                if crate::model::secret_ref_env(&name).is_none() {
                    check_var_name(&name)?;
                }
                (String::new(), Some(name))
            }
            _ => return Err(Error::BadRequest("a Git login takes a password, or the secret that holds it (not both)".into())),
        };
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let Source::Git { url, .. } = &svc.source else { return Err(Error::Conflict("only a Git URL source fetches with a login".into())) };
        let host = git_host(url).ok_or_else(|| Error::BadRequest("the source URL has no host".into()))?;
        // A reference is bound to whoever sets it as production's runtime read (roll secrets'
        // `bind_ref_runtime`: the gate already asked for deploy), read as them at each fetch.
        let maker = match secret.as_deref().map(|s| (s, crate::model::secret_ref_env(s))) {
            Some((r, Some(Ok(e)))) => {
                if e != PRODUCTION {
                    return Err(Error::BadRequest(format!("a Git login's reference names production's secret (roll://production/…), not {e}'s: fetches are the service's, whatever environment deploys")));
                }
                let Some(who) = who else { return Err(Error::BadRequest("a Git login's roll:// secret is set through the API, by a person who may reveal it".into())) };
                Some(self.deps.secrets.bind_ref_runtime(who, &svc.project, service, r, PRODUCTION).await.map_err(|why| integrations::StepUp::or(why, |why| Error::Forbidden(format!("{r}: {why:#}"))))?)
            }
            Some((_, Some(Err(e)))) => return Err(e),
            _ => None,
        };
        let sid = service.to_string();
        let audit = audit.map(|a| a.with("host", &host));
        self.audited(audit, move |s| s.set_git_login(&sid, &host, &username, &password, secret.as_deref(), maker.as_deref())).await?;
        self.service(service).await
    }

    pub async fn delete_git_login(self: &Arc<Self>, service: &str, actor: Option<String>) -> Result<Service> {
        let sid = service.to_string();
        self.audited([Audit::service("git_login.removed", service, "", actor, json!({}))], move |s| s.delete_git_login(&sid)).await?;
        self.service(service).await
    }

    /// `PUT …/github`: connect a Git URL service on the App's host to roll's GitHub App, through
    /// the installation that sees its repository (admin: installations span tenants). Fetches
    /// then use the installation's short-lived tokens, and deploys post commit statuses.
    pub async fn put_github(self: &Arc<Self>, service: &str, actor: Option<String>) -> Result<Service> {
        let app = self.github.get().cloned().ok_or_else(|| Error::Conflict("roll's GitHub App isn't set up on this node".into()))?;
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let Source::Git { url, .. } = &svc.source else { return Err(Error::Conflict("only a Git URL source connects to GitHub".into())) };
        let host = app.host().ok_or_else(|| Error::Conflict("roll's GitHub App isn't set up on this node".into()))?;
        let (owner, repo) = github_repo(url, &host).ok_or_else(|| Error::BadRequest(format!("{url} isn't a repository on {host}")))?;
        let installation = app
            .installation_for(&owner, &repo)
            .await
            .map_err(|e| Error::Internal(format!("asking GitHub: {e:#}")))?
            .ok_or_else(|| Error::Conflict(format!("roll's GitHub App isn't installed on {owner}/{repo}: install it there first")))?;
        let (sid, full) = (service.to_string(), format!("{owner}/{repo}"));
        let entry = Audit::service("github.connected", service, "", actor, json!({ "repo": full, "installation": installation }));
        self.audited([entry], move |s| s.set_git_github(&sid, installation, &full)).await?;
        self.service(service).await
    }

    pub async fn delete_github(self: &Arc<Self>, service: &str, actor: Option<String>) -> Result<Service> {
        let sid = service.to_string();
        self.audited([Audit::service("github.disconnected", service, "", actor, json!({}))], move |s| s.delete_git_github(&sid)).await?;
        self.service(service).await
    }

    /// One of roll's GitHub App's verified `push` or `pull_request` deliveries (roll code passes
    /// them on, signature checked): queued for each Git URL service connected to its repository
    /// through its installation, run on the service's owner as the service's own hook's would be
    /// (so a connected service needs no hook). Only what deciding reads is kept.
    pub fn github_event(&self, event: &str, body: &[u8]) {
        // In the webhook's own call, before GitHub hears back: a crash after the answer loses
        // nothing (the store is the queue).
        let Ok(p) = serde_json::from_slice::<Value>(body) else { return };
        let (Some(repo), Some(installation)) = (p["repository"]["full_name"].as_str(), p["installation"]["id"].as_u64()) else { return };
        let Ok(services) = self.store.connected_to(installation, repo) else { return };
        if services.is_empty() {
            return;
        }
        let pr = &p["pull_request"];
        let kept = match event {
            // `sender.id`: who pushed, by GitHub's id (an `author` email's person).
            "push" => json!({ "ref": p["ref"], "after": p["after"], "head_commit": { "message": p["head_commit"]["message"] }, "sender": { "id": p["sender"]["id"] } }),
            "pull_request" => json!({ "action": p["action"], "number": p["number"], "pull_request": {
                "number": pr["number"], "title": pr["title"],
                "head": { "ref": pr["head"]["ref"], "sha": pr["head"]["sha"], "repo": { "id": pr["head"]["repo"]["id"] } },
                "base": { "repo": { "id": pr["base"]["repo"]["id"] } },
            } }),
            _ => return,
        }
        .to_string();
        for svc in services {
            if let Err(err) = self.store.queue_github_event(&svc, event, &kept) {
                tracing::warn!(error = %err, "apps: a GitHub App event couldn't be queued");
            }
        }
    }

    /// Run the queued App events of the services this node owns (each claimed before it runs).
    pub(crate) async fn run_github_events(self: &Arc<Self>) -> bool {
        // Each service this node owns, its own oldest first: one nobody owns yet (asleep; the
        // keeper gives it an owner) never holds up the rest.
        let Ok(waiting) = self.db(|s| s.github_event_services()).await else { return true };
        let pending = !waiting.is_empty();
        let mut queued = Vec::new();
        for service in waiting {
            if !self.owns(&service) {
                let key = lease_key(&service);
                if self.deps.cluster.preferred(&key).is_some_and(|n| n.id == self.deps.cluster.node_id()) {
                    let _ = self.deps.cluster.lease(&key).await;
                }
                if !self.owns(&service) { continue; }
            }
            if let Ok(rows) = self.db(move |s| s.github_events_of(&service)).await {
                queued.extend(rows);
            }
        }
        for (id, service, event, body) in queued {
            let claimed = id.clone();
            if !self.db(move |s| s.take_github_event(&claimed)).await.unwrap_or(false) {
                continue;
            }
            let sid = service.clone();
            let Ok(svc) = self.db(move |s| s.service(&sid)).await else { continue };
            let Ok(body) = serde_json::from_str::<Value>(&body) else { continue };
            let sender = body["sender"]["id"].as_u64();
            let w = hooks::Webhook { body, event: Some(event), sender };
            match self.git_event(&service, &svc, &w, None, "github app").await {
                Ok(hooks::HookOutcome::Ignored(why)) => self.logs.sink(format!("env:{service}/production"), crate::logs::Stream::System).line(format!("GitHub: {why}")),
                Ok(_) => {}
                Err(e) => self.logs.sink(format!("env:{service}/production"), crate::logs::Stream::System).line(format!("GitHub: {e}")),
            }
        }
        pending
    }

    /// `POST …/cache/purge {paths?, tags?}`: the environment's kept answers for those paths (a
    /// trailing `*` is a prefix; at most 100) and with those tags (at most 100), or all of them.
    /// Runs on the owner, which keeps them.
    pub async fn purge_cache(self: &Arc<Self>, service: &str, env: &str, body: Value) -> Result<Value> {
        self.service_env(service, env).await?;
        let paths = match body.get("paths") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) if !a.is_empty() && a.len() <= 100 => Some(
                a.iter()
                    .map(|p| p.as_str().filter(|p| p.starts_with('/') && p.len() <= 2048).map(str::to_string).ok_or_else(|| Error::BadRequest("paths are absolute paths (`/blog/*` for a prefix)".into())))
                    .collect::<Result<Vec<_>>>()?,
            ),
            Some(_) => return Err(Error::BadRequest("paths is 1–100 paths, or left out for everything".into())),
        };
        let tags = match body.get("tags") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) if !a.is_empty() && a.len() <= 100 => Some(
                a.iter()
                    .map(|t| {
                        t.as_str()
                            .map(|t| t.trim().to_ascii_lowercase())
                            .filter(|t| !t.is_empty() && t.len() <= crate::resp_cache::MAX_TAG && !t.contains(',') && !t.chars().any(char::is_whitespace))
                            .ok_or_else(|| Error::BadRequest("tags are what the app's Cache-Tag or Surrogate-Key named (no commas or spaces, at most 1,024 bytes)".into()))
                    })
                    .collect::<Result<Vec<_>>>()?,
            ),
            Some(_) => return Err(Error::BadRequest("tags is 1–100 tags, or left out".into())),
        };
        let n = self.responses.purge(&env_key(service, env), paths.as_deref(), tags.as_deref());
        // Next.js's cache too, its tags as given (Next's are case-sensitive).
        let next_tags: Option<Vec<String>> = tags.as_ref().map(|_| body["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).map(|t| t.trim().to_string()).collect());
        self.purge_next_cache(service, env, paths.as_deref(), next_tags.as_deref()).await;
        Ok(json!({ "purged": n }))
    }

    /// Where roll's GitHub App is, once rolld has it. Set once.
    pub fn set_github_app(&self, app: Arc<dyn integrations::GitHubApp>) {
        let _ = self.github.set(app);
    }

    /// A Git URL service's GitHub connection still for this URL's repository, with the App.
    pub(crate) async fn github_for(self: &Arc<Self>, service: &str, url: &str) -> Option<(Arc<dyn integrations::GitHubApp>, u64, String, String)> {
        let app = self.github.get().cloned()?;
        let sid = service.to_string();
        let link = self.db(move |s| s.git_github(&sid)).await.ok().flatten()?;
        let (owner, repo) = github_repo(url, &app.host()?)?;
        link.repo.eq_ignore_ascii_case(&format!("{owner}/{repo}")).then_some((app, link.installation, owner, repo))
    }

    /// roll previews' commit status on a Git URL service's GitLab or Bitbucket repository, with
    /// its Git login, sent only to its source's own host (`ci_hosts`). `false` when it has no
    /// login or its host is neither (GitHub's goes through roll's GitHub App). On the service's
    /// owner only (roll previews' fleet hop brings it there).
    pub async fn commit_status(self: &Arc<Self>, service: &str, sha: &str, status: &integrations::CommitStatus) -> anyhow::Result<bool> {
        anyhow::ensure!(self.owns(service), "the service's owner reports for it");
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let Source::Git { url, .. } = &svc.source else { return Ok(false) };
        let remote = self.git_remote(&svc.id, url).await;
        let (Some(host), Some(login)) = (ci_hosts::host_of(url), remote.login()) else { return Ok(false) };
        ci_hosts::post(self.cfg.allow_private, &host, login, sha, status).await?;
        Ok(true)
    }

    /// roll previews' one note on a Git URL service's GitLab merge request or Bitbucket pull
    /// request `number` of `repo` (its path), `existing` edited in place (made again when it's
    /// gone there): its id. `None` when it has no login, its host is neither, or its source is
    /// another repository now (a number is its repository's). On the service's owner only.
    pub async fn pull_request_note(self: &Arc<Self>, service: &str, repo: &str, number: u64, body: &str, existing: Option<u64>) -> anyhow::Result<Option<u64>> {
        anyhow::ensure!(self.owns(service), "the service's owner reports for it");
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let Source::Git { url, .. } = &svc.source else { return Ok(None) };
        let remote = self.git_remote(&svc.id, url).await;
        let (Some(host), Some(login)) = (ci_hosts::host_of(url), remote.login()) else { return Ok(None) };
        let path = match &host {
            ci_hosts::Host::GitLab { project, .. } => project.clone(),
            ci_hosts::Host::Bitbucket { workspace, repo, .. } => format!("{workspace}/{repo}"),
        };
        if !path.eq_ignore_ascii_case(repo.trim_end_matches(".git")) {
            return Ok(None);
        }
        Ok(Some(ci_hosts::note(self.cfg.allow_private, &host, login, number, body, existing).await?))
    }

    /// The repository a Git URL service fetches from: through roll's GitHub App when it's
    /// connected (a short-lived installation token), else with its login when the login is for
    /// this URL's host (a login never goes to another host).
    pub(crate) async fn git_remote<'a>(self: &Arc<Self>, service: &str, url: &'a str) -> git_source::Remote<'a> {
        if let Some((app, installation, owner, repo)) = self.github_for(service, url).await {
            match app.git_login(installation, &owner, &repo).await {
                Ok(login) => return git_source::Remote::new(self.cfg.allow_private, url, Some(login)),
                Err(e) => tracing::warn!(service, error = %e, "apps: roll's GitHub App gave no token; fetching without it"),
            }
        }
        let sid = service.to_string();
        let login = self.db(move |s| s.git_login_secret(&sid)).await.ok().flatten().filter(|(l, _)| Some(&l.host) == git_host(url).as_ref());
        let login = match login {
            // Read from the project's production secrets (what the service runs with), each use.
            // A reference: read as whoever chose it may now.
            Some((l, _)) if l.secret.as_deref().is_some_and(|s| s.starts_with("roll://")) => {
                let r = l.secret.clone().expect("matched");
                let sid = service.to_string();
                let found = self.db(move |s| Ok((s.service(&sid)?.project, s.git_login_maker(&sid)?))).await.ok();
                let read = match found {
                    Some((project, Some(maker))) => self.deps.secrets.resolve_as(&project, PRODUCTION, service, &r, &maker).await.map_err(|e| format!("{e:#}")),
                    _ => Err("nobody is bound to it: set it again".to_string()),
                };
                match read {
                    Ok(v) => Some((l.username, v)),
                    Err(why) => {
                        tracing::warn!(service, reference = %r, "apps: a Git login's reference didn't resolve ({why}); fetching without it");
                        None
                    }
                }
            }
            Some((l, _)) if l.secret.is_some() => {
                let key = l.secret.clone().expect("matched");
                let sid = service.to_string();
                let project = self.db(move |s| s.service(&sid)).await.ok().map(|s| s.project);
                let read = match project {
                    Some(p) => self.deps.secrets.resolve(&p, crate::model::PRODUCTION, service).await.ok(),
                    None => None,
                };
                match read.and_then(|vars| vars.into_iter().find(|v| v.name == key)) {
                    Some(v) => Some((l.username, v.value)),
                    None => {
                        tracing::warn!(service, secret = %key, "apps: a Git login's secret couldn't be read; fetching without it");
                        None
                    }
                }
            }
            Some((l, password)) => Some((l.username, password)),
            None => None,
        };
        git_source::Remote::new(self.cfg.allow_private, url, login)
    }

    pub async fn delete_registry(self: &Arc<Self>, service: &str, actor: Option<String>) -> Result<Service> {
        let sid = service.to_string();
        self.audited([Audit::service("registry.removed", service, "", actor, json!({}))], move |s| s.delete_registry(&sid)).await?;
        self.registry_changed(service, None).await;
        self.service(service).await
    }

    /// A service's registry login changed (None: removed, or its registry changed): wherever
    /// the runtime keeps a copy, and in what its environments make instances of.
    async fn registry_changed(&self, service: &str, login: Option<&crate::runtime::RegistryLogin>) {
        for l in self.lives().into_iter().filter(|l| l.service == service) {
            l.set_registry(login);
        }
        self.deps.runtime.registry_login_changed(service, login).await;
    }

    pub fn url(&self, slug: &str) -> String {
        let port = self.cfg.url_port.filter(|p| !((self.cfg.scheme == "http" && *p == 80) || (self.cfg.scheme == "https" && *p == 443)));
        match port {
            Some(p) => format!("{}://{slug}.{}:{p}", self.cfg.scheme, self.cfg.domain),
            None => format!("{}://{slug}.{}", self.cfg.scheme, self.cfg.domain),
        }
    }

    /// One environment's summary, its service and deployments read for it.
    async fn summary(self: &Arc<Self>, e: &EnvRow) -> Result<EnvironmentSummary> {
        let (sid, env, active) = (e.service.clone(), e.name.clone(), e.active.clone());
        let (svc_row, latest, active) = self
            .db(move |s| {
                let latest = s.deployments(&sid, &env, 1, None)?.pop().map(|d| LatestRef { made: MadeWith::of(&d), id: d.id, status: d.status });
                let active = active.and_then(|a| s.deployment(&a).ok()).map(|d| DeployRef { made: MadeWith::of(&d), id: d.id, revision: d.revision, created_at: d.created_at });
                Ok((s.service(&sid).ok(), latest, active))
            })
            .await?;
        self.summarize(e, svc_row.as_ref(), latest, active).await
    }

    /// An environment's summary from what was read of it: its service's row, its newest
    /// deployment and its live one.
    async fn summarize(self: &Arc<Self>, e: &EnvRow, svc_row: Option<&ServiceRow>, latest: Option<LatestRef>, active: Option<DeployRef>) -> Result<EnvironmentSummary> {
        let public = svc_row.map(|s| s.run.public).unwrap_or(true);
        let state = if latest.as_ref().is_some_and(|l| l.status.pending()) {
            InstanceState::Deploying
        } else {
            // Deployed but not loaded on this node yet (or between a switch and its commit):
            // nothing runs, which is asleep, not "not deployed".
            match self.lives.lock().get(&env_key(&e.service, &e.name)).map(|l| l.state()) {
                Some(InstanceState::None) | None if e.active.is_some() => InstanceState::Stopped,
                Some(s) => s,
                None => InstanceState::None,
            }
        };
        let mut attention = Vec::new();
        if self.lives.lock().get(&env_key(&e.service, &e.name)).is_some_and(|l| l.crash_loop().is_some()) {
            attention.push("crash_loop");
        }
        if self.capped(&e.service) {
            attention.push("capped");
        }
        if e.paused {
            attention.push("paused");
        }
        if e.held_by.is_some() {
            attention.push("held");
        }
        if e.maintenance.is_some() {
            attention.push("maintenance");
        }
        if latest.as_ref().is_some_and(|l| l.status == DeployStatus::Failed) {
            attention.push("deploy_failed");
        }
        // Cached for a minute per environment ([`Apps::needs_deploy`]), so a list stays cheap.
        let needs_deploy = match (&e.active, svc_row) {
            (Some(a), Some(svc)) => self.needs_deploy(&svc.for_env(e).unwrap_or_else(|_| svc.clone()), e, a).await?,
            _ => false,
        };
        let region = self.cfg.regions.of(&e.run, &svc_row.map(|s| s.run.clone()).unwrap_or_default()).0;
        let plan = active.as_ref().and_then(|a| a.made.clone()).or_else(|| latest.as_ref().and_then(|l| l.made.clone()));
        Ok(EnvironmentSummary { name: e.name.clone(), state, url: public.then(|| self.url(&e.slug)), active, latest, plan, attention, needs_deploy, ephemeral: e.ephemeral, region })
    }

    pub async fn patch_service(self: &Arc<Self>, id: &str, body: Value, actor: Option<String>, gate: ProductionCode<'_>) -> Result<Service> {
        let o = body.as_object().ok_or_else(|| Error::BadRequest("the body is an object".into()))?.clone();
        only_fields(&o, &["name", "source", "build", "run"])?;
        let sid = id.to_string();
        let mut row = self.db(move |s| s.service(&sid)).await?;
        let was = row.clone();
        // The settings as the service's GET shows them (they hold no secret: its logins and
        // variables have routes of their own).
        let settings = |r: &ServiceRow| json!({ "name": r.name, "source": r.source, "build": r.build, "run": r.run });
        let before = settings(&row);
        if let Some(n) = o.get("name") {
            let n = n.as_str().ok_or_else(|| Error::BadRequest("name is a string".into()))?;
            check_name("a service name", n)?;
            row.name = n.to_string();
        }
        let (mut forget_login, mut forget_git) = (false, false);
        let before_source = o.get("source").map(|_| row.source.clone());
        if let Some(s) = o.get("source") {
            let source: Source = serde_json::from_value(s.clone()).map_err(|e| Error::BadRequest(format!("source: {e}")))?;
            self.check_source(&source)?;
            // A registry login belongs to its registry: another one never receives it.
            let registry = |s: &Source| match s {
                Source::Image { image } => Some(image_registry(image)),
                _ => None,
            };
            forget_login = registry(&row.source) != registry(&source);
            // So does a Git login its repository: one given for a repository is never used for
            // another, even on the same host.
            let git = |s: &Source| match s {
                Source::Git { url, .. } => git_repo(url),
                _ => None,
            };
            forget_git = git(&row.source) != git(&source);
            row.source = source;
        }
        let repo_moved = matches!((&before_source, &row.source), (Some(Source::Repo { repo: a, .. }), Source::Repo { repo: b, .. }) if a != b) || matches!((&before_source, &row.source), (Some(Source::Repo { .. }), s) if !matches!(s, Source::Repo { .. }));
        row.build = merge(&row.build, o.get("build"), "build")?;
        // The private repos its submodules may come from were allowed for the repo it was built
        // from: another repo starts with none unless this request names them (and is lent read).
        if repo_moved && o.get("build").and_then(|b| b.get("submodule_repos")).is_none() {
            row.build.submodule_repos = None;
        }
        row.build.check()?;
        function::check_settings(&row.source, &row.build)?;
        let was_tcp = row.run.tcp;
        row.run = row.run.merged(o.get("run"))?;
        if let Some(t) = row.template.as_deref().and_then(|t| template::Template::parse(t).ok()) {
            t.check_run(&row.name, &row.run)?;
        }
        if o.get("run").is_some_and(|r| ["region", "cpu", "max_instances", "sidecars", "volume"].iter().any(|k| r.get(*k).is_some())) {
            self.cfg.check_run(&row.run)?;
        }
        if o.get("run").is_some_and(|r| r.get("release_after").is_some()) || o.get("name").is_some() {
            self.check_release_after(&row.project, Some(id), &row.name, &row.run).await?;
        }
        // A TCP service's checks connect to its port, another's are HTTP: a switch with checks of
        // the old kind waits until they're changed.
        if row.run.tcp != was_tcp {
            let sid = id.to_string();
            if let Some(e) = self.db(move |s| s.environments(&sid)).await?.into_iter().find(|e| e.checks.iter().any(|c| c.tcp != row.run.tcp)) {
                return Err(Error::Conflict(format!("{}'s uptime checks are {} checks: remove them (checks: null) or make them {} checks first", e.name, if was_tcp { "TCP" } else { "HTTP" }, if was_tcp { "HTTP" } else { "TCP" })));
            }
        }
        // What production runs is the service's settings at the head of its branch: changing that
        // code asks what running code of one's choosing there asks (review 30, finding 1).
        if runs_new_code(&was, &row) {
            let sid = id.to_string();
            if self.db(move |s| s.environment_if(&sid, model::PRODUCTION)).await?.is_some() {
                self.check_production_code(&row.project, id, gate).await?;
            }
        }
        let r = row.clone();
        let changes = crate::audit::changes(&body, &before, &settings(&row), |_| true);
        let entry = Audit::service("settings", id, "", actor, json!({ "changed": crate::audit::keys(&body), "changes": changes }));
        self.audited([entry], move |s| {
            s.update_service(&r)?;
            if forget_login {
                s.delete_registry(&r.id)?;
            }
            if forget_git {
                s.delete_git_login(&r.id)?;
                // Another repository's tags are none of what was seen in this one.
                s.clear_deploy_tags(&r.id)?;
                s.delete_git_github(&r.id)?;
            }
            Ok(())
        })
        .await?;
        if forget_login {
            self.registry_changed(id, None).await;
        }
        self.service(id).await
    }

    /// `run.release_after` names another service of the project, and following leaders from it
    /// never comes back to this one (`name`, `id` when it's made already): a 400 otherwise.
    async fn check_release_after(self: &Arc<Self>, project: &str, id: Option<&str>, name: &str, run: &Run) -> Result<()> {
        let Some(leader) = run.release_after.clone() else { return Ok(()) };
        if leader == name {
            return Err(Error::BadRequest("run.release_after names this service: name the one it goes live after".into()));
        }
        let p = project.to_string();
        let others: Vec<ServiceRow> = self.db(move |s| s.services(Some(&p))).await?.into_iter().filter(|s| Some(s.id.as_str()) != id).collect();
        if !others.iter().any(|s| s.name == leader) {
            return Err(Error::BadRequest(format!("run.release_after: {leader} isn't a service of this project (a leader is in the same project)")));
        }
        let mut chain = vec![name.to_string(), leader.clone()];
        let mut at = leader;
        while let Some(next) = others.iter().find(|s| s.name == at).and_then(|s| s.run.release_after.clone()) {
            if next == name {
                chain.push(next);
                return Err(Error::BadRequest(format!("run.release_after makes a cycle ({}): one of them has to go live first", chain.join(" after "))));
            }
            // A cycle among the others (made before this check) isn't this one's.
            if chain.contains(&next) {
                break;
            }
            chain.push(next.clone());
            at = next;
        }
        Ok(())
    }

    /// `DELETE …/services/{id}`: the service stops and is hidden, kept for
    /// [`DELETED_KEPT_MS`] (its environments, volumes, images, backups, domains and name) for
    /// [`Apps::restore_service`]; the prune sweep deletes it for good after that, its roll secrets
    /// folders as `by` (who deletes it now). A deleted service's delete deletes it for good now,
    /// its folders as `who`: what it did with them, when it had any (`{secrets: {deleted, kept}}`).
    pub async fn delete_service(self: &Arc<Self>, id: &str, actor: Option<String>, who: integrations::Asker<'_>, by: Option<String>) -> Result<Option<Value>> {
        let sid = id.to_string();
        let (row, deleted) = self.db(move |s| s.service_any(&sid)).await?;
        if deleted.is_some() {
            let folders = self.purge_service(id, integrations::Deleter::Asking(who), actor).await?;
            return Ok((!folders.is_empty()).then(|| json!({ "secrets": folders_answer(&folders) })));
        }
        // Not while a copy follows a source into it: only its environment reaches the source to
        // drop the slot there.
        self.refuse_followed(id, None).await?;
        // Nothing it queued builds or goes live behind the delete.
        let sid = id.to_string();
        for d in self.db(move |s| s.pending_deployments(&sid)).await? {
            self.cancel(id, &d.environment, &d.id).await.ok();
        }
        // Nor one waiting for its leader's release.
        let sid = id.to_string();
        for (dep, _) in self.db(move |s| s.waiting_releases(&sid, None)).await? {
            let _ = self.db(move |s| s.end_release_wait(&dep, DeployStatus::Canceled, "the service was deleted")).await;
        }
        // A template's preview databases go now, never kept for a restore (their previews make
        // them again, empty): kept, each would hold a place in the caps.
        if row.template.is_some() {
            self.drop_template_previews(id).await;
        }
        let (sid, now) = (id.to_string(), self.store.now()?);
        if !self.audited([Audit::service("deleted", id, "", actor, json!({}))], move |s| s.set_deleted(&sid, Some(now), by.as_deref())).await? {
            return Ok(None);
        }
        // From here no request, hostname, hook or sweep finds it: what runs stops.
        self.hosts_changed();
        let sid = id.to_string();
        for e in self.db(move |s| s.environments(&sid)).await? {
            self.teardown_live(id, &e.name).await;
            self.drop_peer(id, &e.name).await;
        }
        self.drop_sandboxes(id, None).await;
        for name in self.deps.runtime.list(Some(id)).await {
            self.deps.runtime.remove(&name).await;
        }
        self.settings_changed();
        self.drop_link_keys(id, who).await;
        self.unplace(id).await;
        Ok(None)
    }

    /// A deleted service's link keys out of its folders at once, as whoever deletes it (roll
    /// secrets revokes what it issued for them); the rest of the folder goes at the purge
    /// ([`SecretSource::delete_folders`](integrations::SecretSource::delete_folders)). Only the
    /// keys roll apps wrote for its links ([`crate::store::LinkKeys`]), never a key someone put
    /// there themselves. Refused, they stay until the purge, said in the environment's log; a
    /// restore brings the links back and roll apps resolves them until its next move writes them
    /// again. What a move left in a project it left is tried again too.
    async fn drop_link_keys(self: &Arc<Self>, id: &str, who: integrations::Asker<'_>) {
        self.retry_left_link_keys(id, who).await;
        let sid = id.to_string();
        let Ok(((svc, _), envs)) = self.db(move |s| Ok((s.service_any(&sid)?, s.environments(&sid)?))).await else { return };
        for env in envs.into_iter().filter(|e| !e.ephemeral) {
            let (sid, e) = (id.to_string(), env.name.clone());
            let Ok(wrote) = self.db(move |s| s.link_keys(&sid, &e)).await else { continue };
            let names: crate::store::LinkNames = wrote.into_iter().map(|(k, w)| (k, w.names)).collect();
            let log = self.logs.sink(format!("env:{id}/{}", env.name), crate::logs::Stream::System);
            // A count, never names: they were listed as roll apps, and the log's readers may not
            // read the environment in roll secrets.
            match self.delete_link_keys(integrations::Deleter::Asking(who), &svc.project, &env.name, id, &names, &format!("{}'s links, deleted with the service", svc.name)).await {
                Ok(0) => {}
                Ok(n) => {
                    self.clear_link_keys(id, &env.name, names.into_keys()).await;
                    log.line(format!("links: {n} key(s) deleted from {} with the service", crate::model::service_folder(id)));
                }
                Err(kept) => log.line(format!("links: {} key(s) stay in {} until {}, or the service is purged", kept.names.len(), crate::model::service_folder(id), kept.until)),
            }
        }
    }

    /// Before a move's write (to another project of the same owner): its link keys out of its
    /// folders in the project it leaves, as `who` (whoever moves it), their issued credentials
    /// ending at once ([`Apps::delete_link_keys`]): nothing reads them once it's gone, and its
    /// new project's links write their own. Never holds the move: what roll secrets refuses stays,
    /// recorded by the write (`left_link_keys`) for its next move or delete to try again, and is
    /// named here by environment, key and why. What an earlier move left is tried again first. A
    /// write that then fails leaves the service where it was, its links resolved by roll apps
    /// until its next variables move writes their keys again (as after a restore). The one
    /// refusal that holds it is step-up: the person confirms it's them and moves it again.
    async fn leave_link_keys(self: &Arc<Self>, svc: &crate::store::ServiceRow, who: integrations::Asker<'_>) -> Result<Vec<String>> {
        self.retry_left_link_keys(&svc.id, who).await;
        let sid = svc.id.clone();
        let Ok(envs) = self.db(move |s| s.environments(&sid)).await else { return Ok(Vec::new()) };
        let mut left = Vec::new();
        for env in envs {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            let Ok(wrote) = self.db(move |s| s.link_keys(&sid, &e)).await else { continue };
            let names: crate::store::LinkNames = wrote.into_iter().map(|(k, w)| (k, w.names)).filter(|(_, n)| !n.is_empty()).collect();
            if names.is_empty() {
                continue;
            }
            match self.delete_link_keys(integrations::Deleter::Asking(who), &svc.project, &env.name, &svc.id, &names, &format!("{}'s links, left behind as it moved out of the project", svc.name)).await {
                Ok(_) => self.clear_link_keys(&svc.id, &env.name, names.into_keys()).await,
                Err(KeysKept { step_up: Some(why), .. }) => return Err(Error::StepUpRequired(why)),
                Err(kept) => left.push(format!("its {} link keys {} (roll secrets didn't delete them: {})", env.name, kept.names.join(", "), kept.until)),
            }
        }
        Ok(left)
    }

    /// After a transfer's write: the link keys it recorded as left in `from`'s folders (all of
    /// them, [`crate::store::Store::accept_transfer`]) deleted from there, their issued
    /// credentials ending at once (the move is in, so nothing of it reads them): as whoever offered
    /// it, at their rights now (`offered_by`: the accepter is the other owner, whose token or
    /// session may not reach that project), else as `who`, the accepter. What roll secrets refuses
    /// both stays recorded, for the prune sweep to try again as the offerer, and comes back as
    /// `(links, "its <env> link keys <names> (why)")` for the old side.
    async fn leave_moved_link_keys(self: &Arc<Self>, id: &str, from: &str, who: integrations::Asker<'_>) -> Vec<(usize, String)> {
        let sid = id.to_string();
        let Ok(left) = self.db(move |s| s.left_link_keys(&sid)).await else { return Vec::new() };
        self.delete_left_link_keys(left.into_iter().filter(|l| l.project == from).collect(), Some(who)).await
    }

    /// What earlier moves left in projects the service left, tried again as their makers, then as
    /// `who` (whoever moves or deletes it now).
    async fn retry_left_link_keys(self: &Arc<Self>, id: &str, who: integrations::Asker<'_>) {
        let sid = id.to_string();
        let Ok(left) = self.db(move |s| s.left_link_keys(&sid)).await else { return };
        self.delete_left_link_keys(left, Some(who)).await;
    }

    /// The prune sweep's turn at left link keys whose maker is known and whose hour is up, the
    /// service purged or not (their records outlive it), each claimed first so one node tries it.
    pub(crate) async fn retry_left_link_keys_due(self: &Arc<Self>) {
        let Ok(due) = self.db(|s| s.claim_left_link_keys(LEFT_KEYS_PER_PASS)).await else { return };
        for (_, kept) in self.delete_left_link_keys(due, None).await {
            tracing::info!(kept, "apps: a moved service's link keys stay in a project it left, tried again in an hour");
        }
    }

    /// Each environment's left link keys deleted from the folder of the project the service left:
    /// as the record's maker (who offered or made the move) at their rights now, else as `who`.
    /// A record goes once its keys are gone; one that stays keeps why, and the prune sweep tries
    /// it again an hour on. What stays, as `(links, "its <env> link keys <names> (why)")`.
    async fn delete_left_link_keys(self: &Arc<Self>, left: Vec<crate::store::LeftKeys>, who: Option<integrations::Asker<'_>>) -> Vec<(usize, String)> {
        let mut kept = Vec::new();
        for l in left {
            let message = "its links, left behind as it moved out of the project";
            let mut refused: Vec<KeysKept> = Vec::new();
            let tries = l.maker.as_deref().map(integrations::Deleter::Maker).into_iter().chain(who.map(integrations::Deleter::Asking));
            let mut gone = false;
            for by in tries {
                match self.delete_link_keys(by, &l.project, &l.env, &l.service, &l.names, message).await {
                    Ok(_) => {
                        gone = true;
                        break;
                    }
                    Err(k) => refused.push(k),
                }
            }
            let (sid, p, e) = (l.service.clone(), l.project.clone(), l.env.clone());
            if gone {
                let _ = self.db(move |s| s.drop_left_link_keys(&sid, &p, &e)).await;
                continue;
            }
            let Some(last) = refused.last() else { continue };
            let why = refused.iter().map(|k| k.until.as_str()).collect::<Vec<_>>().join("; then ");
            kept.push((l.names.len(), format!("its {} link keys {} (roll secrets didn't delete them: {why})", l.env, last.names.join(", "))));
            let _ = self.db(move |s| s.keep_left_link_keys(&sid, &p, &e, &why)).await;
        }
        kept
    }

    /// Delete the names roll apps recorded writing for each link (`wrote`) from `service`'s folder
    /// of `env` in `project`, as `who` (the asker's grant, or a stored maker at their rights now),
    /// their issued credentials ending at once (`retire_now`). Only those still there as the
    /// folder's own `no-inherit` keys linked to that resource
    /// ([`integrations::ServiceKey::link_key_of`]), never a key someone put there. How many went
    /// (0: none is there any more), or the names that stay and until when.
    async fn delete_link_keys(&self, who: integrations::Deleter<'_>, project: &str, env: &str, service: &str, wrote: &crate::store::LinkNames, message: &str) -> std::result::Result<usize, KeysKept> {
        if wrote.values().all(Vec::is_empty) {
            return Ok(0);
        }
        let listed = self.deps.secrets.service_keys(project, env, service).await.map_err(|e| KeysKept { names: wrote.values().flatten().cloned().collect(), until: format!("roll secrets answers: {e:#}"), ..Default::default() })?;
        let gone: Vec<String> = wrote.iter().flat_map(|((k, r), names)| names.iter().filter(|n| listed.iter().any(|l| l.name == **n && l.link_key_of(*k, r))).cloned().collect::<Vec<_>>()).collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let who = match who {
            integrations::Deleter::Asking(who) => who,
            integrations::Deleter::Maker(m) => {
                return match self.deps.secrets.delete_keys_as_maker(m, project, env, service, gone.clone()).await {
                    Ok(Ok(_)) => Ok(gone.len()),
                    Ok(Err(why)) => Err(KeysKept { names: gone, until: format!("whoever made or offered the move may delete them ({why})"), ..Default::default() }),
                    Err(e) => Err(KeysKept { names: gone, until: format!("{e:#}"), ..Default::default() }),
                };
            }
            integrations::Deleter::Nobody => return Err(KeysKept { names: gone, until: "someone who may write the folder deletes them".into(), ..Default::default() }),
        };
        match self.deps.secrets.write_folder(who, project, env, service, Vec::new(), gone.clone(), true, message).await {
            Ok(integrations::FolderWrite::Applied { .. }) => Ok(gone.len()),
            Ok(integrations::FolderWrite::Requested { id }) => Err(KeysKept { names: gone, until: format!("roll secrets' change request {id} is applied"), ..Default::default() }),
            Err(e) => Err(KeysKept { names: gone, until: format!("{e:#}"), step_up: integrations::StepUp::of(&e) }),
        }
    }

    /// Roll apps' record of `links`' keys in `env` emptied: they're gone from the folder.
    async fn clear_link_keys(self: &Arc<Self>, id: &str, env: &str, links: impl IntoIterator<Item = (LinkKind, String)>) {
        for (k, r) in links {
            let (sid, e) = (id.to_string(), env.to_string());
            let _ = self.db(move |s| s.put_link_keys(&sid, &e, k, &r, &crate::store::LinkKeys::default())).await;
        }
    }

    /// `POST …/services/{id}/restore`: a deleted service back as it was, its environments'
    /// live deployments loaded again (each wakes or starts as it would after a restart).
    pub async fn restore_service(self: &Arc<Self>, id: &str, actor: Option<String>) -> Result<Service> {
        let sid = id.to_string();
        let (row, deleted) = self.db(move |s| s.service_any(&sid)).await?;
        if deleted.is_none() {
            return Err(Error::Refused(Code::Stale, format!("{} isn't deleted", row.name)));
        }
        // Not into a project that's gone: it would run where nobody finds it. One that goes just now is
        // seen when its card is placed.
        self.project_name(&row.project)?;
        let sid = id.to_string();
        let by = self.db(move |s| s.deleted_by(&sid)).await?;
        let sid = id.to_string();
        if !self.audited([Audit::service("restored", id, "", actor, json!({}))], move |s| s.set_deleted(&sid, None, None)).await? {
            return Err(Error::Refused(Code::Stale, format!("{} isn't deleted", row.name)));
        }
        if let Err(e) = self.place_service(id, &row.project, (0.0, 0.0)).await {
            let sid = id.to_string();
            self.db(move |s| s.set_deleted(&sid, deleted, by.as_deref())).await?;
            return Err(e);
        }
        // A preview's seeded environment back with it: gone if its preview stopped being the repo's
        // own code while the service was deleted (its trust drop listed only services that weren't).
        let sid = id.to_string();
        let seeded: Vec<String> = self
            .db(move |s| {
                let mut out = Vec::new();
                for e in s.environments(&sid)? {
                    if e.name.starts_with("pv-") && s.get_state(&format!("{}{sid}/{}", template_previews::SEEDED, e.name))?.is_some() {
                        out.push(e.name);
                    }
                }
                Ok(out)
            })
            .await?;
        for env in seeded {
            if self.preview_untrusted(&row.project, &env).await? {
                let drop: std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> = Box::pin(self.drop_seeded_env(id, &env));
                drop.await?;
            }
        }
        self.hosts_changed();
        self.settings_changed();
        self.resume_service(id).await;
        self.service(id).await
    }

    /// The deleted services (of a project, or all), newest first: when each was deleted and
    /// when it goes for good.
    pub async fn deleted_services(self: &Arc<Self>, project: Option<String>) -> Result<Value> {
        let rows = self.db(move |s| s.deleted_services(project.as_deref())).await?;
        Ok(rows
            .into_iter()
            .map(|(r, at)| json!({ "id": r.id, "project": r.project, "name": r.name, "deleted_at": at, "purge_at": at + DELETED_KEPT_MS }))
            .collect())
    }

    /// The service's place on its project's canvas goes (a restore places it again).
    async fn unplace(self: &Arc<Self>, id: &str) {
        if let Some(ws) = self.deps.workspace.clone() {
            let sid = id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                if let Some(p) = ws.list(roll_workspace::Scope::All).ok().and_then(|ps| ps.into_iter().find(|p| p.resources.iter().any(|r| r.kind == roll_workspace::Kind::Service && r.r#ref == sid))) {
                    let _ = ws.remove(roll_workspace::Scope::All, &p.id, roll_workspace::Kind::Service, &sid);
                }
            })
            .await;
        }
    }

    /// Delete a service for good, and everything that belongs to it. Its roll secrets folders
    /// (`/services/<id>`) go first, as `who`, while its project still stands for it: what
    /// happened to each, in its activity and the project's audit log (`audit.purged`).
    pub async fn purge_service(self: &Arc<Self>, id: &str, who: integrations::Deleter<'_>, actor: Option<String>) -> Result<Vec<integrations::FolderGone>> {
        let sid = id.to_string();
        let (row, _) = self.db(move |s| s.service_any(&sid)).await?;
        let project = row.project.clone();
        let folders = match self.deps.secrets.delete_folders(who, &project, id).await {
            Ok(f) => f,
            Err(e) => vec![integrations::FolderGone { environment: "*".into(), kept: Some(format!("roll secrets couldn't be asked: {}", outward(&e))) }],
        };
        // In its activity and the project's audit log (entries keep their project).
        if !folders.is_empty() {
            self.audit("purged", id, "", actor, json!({ "name": row.name, "secrets": folders_answer(&folders) })).await;
        }
        // Gone for good: its home goes too (docs/members.md, "The canvas rule").
        if let Some(ws) = self.deps.workspace.clone() {
            let sid = id.to_string();
            let _ = tokio::task::spawn_blocking(move || ws.forget_resource(roll_workspace::Kind::Service, &sid)).await;
        }
        let sid = id.to_string();
        let envs = self.db(move |s| s.environments(&sid)).await?;
        let sid = id.to_string();
        let views = self.db(move |s| s.view_deployments(&sid, None)).await?;
        // Its jobs' ids, for their logs: the rows go with the service.
        let mut jobs = Vec::new();
        for e in &envs {
            let (sid, en) = (id.to_string(), e.name.clone());
            jobs.extend(self.db(move |s| s.jobs_started(&sid, &en, 0, i64::MAX)).await.unwrap_or_default());
        }
        for e in &envs {
            self.teardown_live(id, &e.name).await;
            self.drop_branches(id, &e.name, None).await;
            self.drop_peer(id, &e.name).await;
        }
        self.drop_sandboxes(id, None).await;
        // Every container of it, this process's or an earlier one's, before its volumes: a
        // container left mounting one keeps it.
        for name in self.deps.runtime.list(Some(id)).await {
            self.deps.runtime.remove(&name).await;
        }
        self.drop_view_networks(&views).await;
        // Each environment's volume goes with it (a last backup first, kept a week).
        for e in &envs {
            let had = row.for_env(e).map(|s| s.run.volume.is_some()).unwrap_or(row.run.volume.is_some());
            let (r, ee) = (row.clone(), e.clone());
            // A read that fails: only a preview counts as throwaway, never production's backups.
            let throwaway = self.db(move |s| template_previews::never_backed_up(s, &r, &ee)).await.unwrap_or(e.name.starts_with("pv-"));
            self.last_backup(id, &e.name, had && !throwaway).await;
            if throwaway {
                self.drop_backups(id, &e.name).await;
            }
            if let Err(err) = self.deps.runtime.remove_volume(&volume_name(id, &e.name)).await {
                tracing::warn!(service = %id, env = %e.name, error = %format!("{err:#}"), "apps: a deleted service's volume stays (an environment made again of its name removes it first, or is refused)");
            }
        }
        self.deps.runtime.forget_service(id).await;
        // Links to it from the project's other services go (their next deploy drops the URLs).
        let sid = id.to_string();
        if self.db(move |s| s.delete_links_to(LinkKind::Service, &sid)).await? > 0 {
            self.settings_changed();
        }
        // Its links' own credentials are revoked with it.
        let sid = id.to_string();
        for (kind, r, _, minted) in self.db(move |s| s.links_minted(&sid)).await? {
            if let Some(m) = minted {
                let (sid, r) = (id.to_string(), r.clone());
                let owed = self.db(move |s| s.owe_revocation(&sid, kind, &r, &m.kept)).await?;
                self.revoke_owed(owed).await;
            }
        }
        let sid = id.to_string();
        let deps = self.db(move |s| s.deployments_all(&sid)).await?;
        for d in deps {
            if let Some(img) = &d.image {
                self.deps.builder.remove_image(img).await;
                let i = img.clone();
                let _ = self.db(move |s| s.drop_provenance(&i)).await;
                if let Some(k) = sites::key(img) {
                    self.drop_site(&k).await;
                }
            }
            let id = d.id.clone();
            if let Ok(Some(key)) = self.db(move |s| s.deployment_upload(&id)).await {
                self.drop_upload(&d.id, &key).await;
            }
            let id = d.id.clone();
            if let Ok(Some(key)) = self.db(move |s| s.deployment_source(&id)).await {
                self.delete_upload(&key).await;
            }
            self.logs.delete(&format!("build:{}", d.id)).await;
        }
        self.deps.builder.forget_service(id).await;
        let sid = id.to_string();
        let domains = self.db(move |s| s.custom_domains_of(&sid, None)).await?;
        let sid = id.to_string();
        if let Ok(gone) = self.db(move |s| s.drop_next_cache(&sid, None, true)).await {
            self.drop_cache_objects(gone);
        }
        self.drop_check_failures(id, None).await;
        let sid = id.to_string();
        self.db(move |s| s.delete_service(&sid)).await?;
        // Its hostnames name nothing now.
        self.hosts_changed();
        // Its environments' networks, where no other service of the project has that environment,
        // and their logs.
        for e in &envs {
            self.drop_network_if_unused(&project, &e.name, id).await;
            for key in crate::logs::env_keys(id, &e.name) {
                self.logs.delete(&key).await;
            }
            self.delete_profiles(id, &e.name).await;
        }
        for j in &jobs {
            self.logs.delete(&format!("job:{j}")).await;
        }
        self.release_domains(&domains).await;
        self.drop_builders_if_empty(&project).await;
        self.unplace(id).await;
        self.deps.cluster.retire(&lease_key(id));
        Ok(folders)
    }

    /// The project's builders (closed builds' and the others') once it has no service left, a
    /// deleted one counting: after its last one is purged or moves away. Other nodes' go by
    /// their sweep ([`crate::runtime::Runtime::sweep_build_networks`]).
    pub(crate) async fn drop_builders_if_empty(self: &Arc<Self>, project: &str) {
        let p = project.to_string();
        if self.db(move |s| Ok(s.services(Some(&p))?.is_empty() && s.deleted_services(Some(&p))?.is_empty())).await.unwrap_or(false) {
            self.deps.runtime.remove_build_egress(project).await;
            // Its layers in roll storage too (the next hourly pass tries again on a failure).
            if let Some(c) = self.layer_cache.get()
                && let Err(e) = c.purge(project).await
            {
                tracing::warn!(project, error = %e, "apps: the project's layer cache couldn't be emptied");
            }
        }
    }

    // ── environments ──

    pub async fn environments(self: &Arc<Self>, service: &str) -> Result<Vec<Environment>> {
        let sid = service.to_string();
        self.db(move |s| s.service(&sid)).await?;
        let sid = service.to_string();
        let rows = self.db(move |s| s.environments(&sid)).await?;
        let mut out = Vec::new();
        for r in rows {
            out.push(self.environment_view(r).await?);
        }
        Ok(out)
    }

    pub async fn environment(self: &Arc<Self>, service: &str, env: &str) -> Result<Environment> {
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        self.environment_view(row).await
    }

    /// `GET …/pending`: what the next deploy changes (Railway's staged changes). The
    /// environment's own variables added, removed or changed since its live deployment went
    /// live (names only, from the snapshot kept at its switch; null when it has none, a
    /// deployment from before snapshots), and the run settings the service sets that the live
    /// deployment doesn't run with. Links and project secrets move `needs_deploy` too, unnamed.
    /// The digest a deployment of `svc` in `env` goes live with: roll secrets' for the environment,
    /// and, when its variables name other environments' secrets (bound to their makers), each of
    /// those folders' as its maker may read it now, so a change there (or the maker losing it)
    /// reads as needing a deploy. None: no digest to compare.
    pub(crate) async fn secrets_digest_of(self: &Arc<Self>, svc: &ServiceRow, env: &str) -> Option<String> {
        let own = self.deps.secrets.digest_for(&svc.project, env, &svc.id).await.ok().flatten();
        let (sid, e) = (svc.id.clone(), env.to_string());
        let makers = self.db(move |s| s.variable_makers(&sid, &e)).await.unwrap_or_default();
        if makers.is_empty() {
            return own;
        }
        let (sid, e) = (svc.id.clone(), env.to_string());
        let vars = self.db(move |s| s.variables(&sid, &e)).await.unwrap_or_default();
        use roll_crypto::sha2::Digest;
        let mut h = roll_crypto::sha2::Sha256::new();
        h.update(own.unwrap_or_default());
        for (name, maker) in &makers {
            let Some(r) = vars.get(name) else { continue };
            let d = self.deps.secrets.digest_as(&svc.project, env, &svc.id, r, maker).await.unwrap_or_else(|e| format!("refused: {e}"));
            h.update(format!("|{name}={d}"));
        }
        Some(format!("bound:{}", hex::encode(h.finalize())))
    }

    pub async fn pending(self: &Arc<Self>, service: &str, env: &str) -> Result<Value> {
        let (svc, row) = self.service_env(service, env).await?;
        let Some(active) = row.active.clone() else { return Ok(json!({ "variables": null, "run": [], "secrets": null })) };
        let a = active.clone();
        let (dep, then, digest_then) = self.db(move |s| Ok((s.deployment(&a)?, s.snapshot(&a)?, s.secrets_digest(&a)?))).await?;
        // The project's secrets since it went live (null: no digest to compare).
        let secrets = match (digest_then, self.secrets_digest_of(&svc, env).await) {
            (Some(then), Some(now)) => Value::Bool(then != now),
            _ => Value::Null,
        };
        let (sid, e) = (service.to_string(), env.to_string());
        let now = self.db(move |s| s.variables(&sid, &e)).await?;
        let variables = then.map(|then| {
            let then = then.vars;
            let added: Vec<&String> = now.keys().filter(|k| !then.contains_key(*k)).collect();
            let removed: Vec<&String> = then.keys().filter(|k| !now.contains_key(*k)).collect();
            let changed: Vec<&String> = now.iter().filter(|(k, v)| then.get(*k).is_some_and(|t| t != *v)).map(|(k, _)| k).collect();
            json!({ "added": added, "removed": removed, "changed": changed })
        });
        // Only what the service sets: the deployment also holds what its build worked out (a
        // Dockerfile's port, a plan's start command).
        // As the environment runs it: the service's settings with its own over them.
        let want = serde_json::to_value(svc.for_env(&row).map_or(svc.run.clone(), |s| s.run)).unwrap_or_default();
        let has = serde_json::to_value(&dep.run).unwrap_or_default();
        let run: Vec<&String> = want.as_object().into_iter().flatten().filter(|(k, v)| has.get(k.as_str()) != Some(*v)).map(|(k, _)| k).collect();
        Ok(json!({ "variables": variables, "run": run, "secrets": secrets }))
    }

    /// Whether the environment's settings, variables or links changed since its active
    /// deployment `active`: cached ([`Apps::needs`]) since working it out is the expensive part of
    /// an environment's read, and the dashboard reads it every few seconds.
    async fn needs_deploy(self: &Arc<Self>, svc: &ServiceRow, r: &EnvRow, active: &str) -> Result<bool> {
        use std::sync::atomic::Ordering::SeqCst;
        let key = env_key(&r.service, &r.name);
        let seen = self.settings_gen.load(SeqCst);
        // The project's secrets moved: worked out again at once, not after the minute.
        let digest = self.secrets_digest_of(svc, &r.name).await;
        if let Some((at, g, a, d, v)) = self.needs.lock().get(&key)
            && *g == seen
            && a == active
            && *d == digest
            && at.elapsed() < Duration::from_secs(60)
        {
            return Ok(*v);
        }
        let a = active.to_string();
        let dep = self.db(move |s| s.deployment(&a)).await?;
        let v = match self.listed_vars(svc, r, &dep.id).await {
            Ok(v) if dep.vars_hash.starts_with("4:") => fingerprint(&v.vars_for_hash(), svc, &r.egress) != dep.vars_hash,
            Ok(v) if dep.vars_hash.starts_with("3:") => fingerprint_v3(&v.vars_for_hash(), svc, &r.egress) != dep.vars_hash,
            Ok(v) if dep.vars_hash.starts_with("2:") => fingerprint_v2(&v.vars_for_hash(), svc) != dep.vars_hash,
            // From before settings counted by what they set: any setting added since moves its
            // hash, so what `/pending` names decides (variables, run settings, secrets).
            Ok(_) => self.pending(&r.service, &r.name).await.is_ok_and(|p| {
                let vars = p["variables"].as_object().is_some_and(|m| m.values().any(|l| l.as_array().is_some_and(|a| !a.is_empty())));
                vars || p["run"].as_array().is_some_and(|a| !a.is_empty()) || p["secrets"] == Value::Bool(true)
            }),
            Err(_) => false,
        };
        // Kept only if nothing changed while it was worked out.
        if self.settings_gen.load(SeqCst) == seen {
            self.needs.lock().insert(key, (std::time::Instant::now(), seen, active.to_string(), digest, v));
        }
        Ok(v)
    }

    /// What a deploy of `env`'s own branch would put live, when only what people put there would
    /// (docs/mcp.md, "A service's own deploy"): the service deploys a roll code repo; the
    /// environment isn't a preview's, production, one that asks for approvals or one that follows
    /// tags; something is live in it; and its settings and variables (its own run overrides
    /// included) are what that live deployment went live with. The branch and whether its head is
    /// a landing are roll code's to say (rolld's `apps-own-deploy`). `Err`: why not.
    pub async fn own_deploy_state(self: &Arc<Self>, service: &str, env: &str) -> std::result::Result<OwnDeploy, String> {
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, deleted) = self.db(move |s| s.service_any(&sid)).await.map_err(|e| e.to_string())?;
        if deleted.is_some() {
            return Err("the service was deleted".into());
        }
        let Source::Repo { repo, .. } = &svc.source else { return Err("it doesn't deploy a roll code repo".into()) };
        let sid = svc.id.clone();
        let row = self.db(move |s| s.environment(&sid, &e)).await.map_err(|e| e.to_string())?;
        if row.ephemeral || row.name == crate::model::PRODUCTION {
            return Err(format!("{} is never deployed on its own", row.name));
        }
        if row.approvals > 0 {
            return Err(format!("{} asks for approvals", row.name));
        }
        if row.follow_tag {
            return Err(format!("{} follows tags", row.name));
        }
        // A freeze holds every deploy but an admin's override, which is never a service's own.
        if row.freeze.as_ref().is_some_and(|f| f.on(code_sql::now_ms())) {
            return Err(format!("a deploy freeze is on in {}", row.name));
        }
        let active = row.active.clone().ok_or_else(|| format!("nothing is live in {} yet", row.name))?;
        let a = active.clone();
        let dep = self.db(move |s| s.deployment(&a)).await.map_err(|e| e.to_string())?;
        // A `roll://` reference nobody is bound to (one kept from before roll apps bound them),
        // or one that doesn't resolve: its value isn't what the hash covers, so it could change
        // behind it.
        let (sid, e) = (svc.id.clone(), row.name.clone());
        let unbound = self.db(move |s| s.unbound_references(&sid, &e)).await.map_err(|e| e.to_string())?;
        if let Some((name, _)) = unbound.first() {
            return Err(format!("{}'s {name} is a roll:// reference nobody is bound to", row.name));
        }
        let svc_env = svc.for_env(&row).map_err(|e| e.to_string())?;
        let vars = self.listed_vars(&svc_env, &row, &dep.id).await.map_err(|e| e.to_string())?;
        if let Some(r) = vars.refused.first() {
            return Err(format!("{}'s {r}", row.name));
        }
        // The `4:` form only: an older deployment's hash doesn't say where it was built from.
        let now = fingerprint(&vars.vars_for_hash(), &svc_env, &row.egress);
        if !dep.vars_hash.starts_with("4:") || now != dep.vars_hash {
            return Err(format!("{}'s settings, variables or source changed since what's live went live (or it went live before roll kept its source in the hash: a person's deploy first)", row.name));
        }
        // What the project's secrets hold now (a reference's value) is what went live with it.
        let a = dep.id.clone();
        if let Some(then) = self.db(move |s| s.secrets_digest(&a)).await.map_err(|e| e.to_string())?
            && self.secrets_digest_of(&svc_env, &row.name).await.as_ref() != Some(&then)
        {
            return Err(format!("{}'s secrets changed since what's live went live", row.name));
        }
        Ok(OwnDeploy { repo: repo.clone(), branch: row.branch.clone(), active, vars_hash: now })
    }

    /// `service` changed: whoever follows it reads it again.
    pub fn changed(&self, service: &str) {
        // What a host names may have changed with it (made private, a domain, an environment).
        self.hosts_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = self.changes.send(service.to_string());
    }

    pub fn subscribe_changes(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.changes.subscribe()
    }

    /// What its instances are doing, in memory: a follower compares it each second (instances
    /// wake, sleep and crash without anyone changing anything).
    pub fn instances_digest(&self, service: &str) -> String {
        let mut lives: Vec<Arc<EnvLive>> = self.lives.lock().values().filter(|l| l.service == service).cloned().collect();
        lives.sort_by(|a, b| a.env.cmp(&b.env));
        let mut out = String::new();
        for l in lives {
            out.push_str(&format!("{}:{:?}:{:?};", l.env, l.state(), l.canary()));
            for i in l.instances() {
                out.push_str(&format!("{}={:?},", i.name, i.state()));
            }
        }
        out
    }

    /// Something a deployment's fingerprint reads changed: every cached `needs_deploy` is stale.
    /// Forget every host's kept answer ([`Apps::env_for_host`]).
    pub(crate) fn hosts_changed(&self) {
        self.hosts_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether `env` of `service` is protected to roll's rules ([`Store::env_protected`]): what
    /// apps' own second checks build their resources with. `None` when it can't be read (no rule
    /// limited to unprotected resources reaches it then).
    pub fn env_protected(&self, service: &str, env: &str) -> Option<bool> {
        self.read_env_protected(service, env).ok().flatten()
    }

    /// [`Apps::env_protected`] as rolld's gate is told it: `Ok(None)` for no such service, `Err` when
    /// it couldn't be read, which the gate never takes for either answer.
    pub fn read_env_protected(&self, service: &str, env: &str) -> std::result::Result<Option<bool>, String> {
        known(self.store.env_protected(service, env, &|p, k, r| masked_under(&self.deps.resources, p, k, r)))
    }

    /// Whether `put` does nothing to `env` but stop its deploys: a freeze set, or one that holds
    /// all of what the one there holds ([`crate::freeze::Freeze::keeps`]). Lifting or shortening one
    /// isn't, nor is one with another setting beside it, nor anything that can't be read.
    pub fn only_stops(&self, service: &str, env: &str, put: &Value) -> bool {
        let Some(f) = put.as_object().filter(|o| o.len() == 1).and_then(|o| o.get("freeze")).filter(|f| !f.is_null()) else { return false };
        let Some(new) = serde_json::from_value::<crate::freeze::Freeze>(f.clone()).ok().filter(|f| f.check().is_ok()) else { return false };
        match self.store.environment(service, env) {
            Ok(e) => e.freeze.is_none_or(|was| new.keeps(&was, code_sql::now_ms())),
            Err(Error::NotFound(_)) => true,
            Err(_) => false,
        }
    }

    /// Every environment of each of `services`, with what [`Apps::env_protected`] says of it
    /// ([`Store::environments_seen`]).
    pub fn environments_seen(&self, services: &[String]) -> Result<HashMap<String, Vec<store::EnvironmentSeen>>> {
        let (resources, asked) = (&self.deps.resources, std::cell::RefCell::new(HashMap::new()));
        self.store.environments_seen(services, &|p, k, r| asked.borrow_mut().entry((p.to_string(), k.as_str(), r.to_string())).or_insert_with(|| resources.mask_digest(p, k, r).ok().flatten()).clone())
    }

    /// Whether `service` as a whole (its settings, its links: what production runs at its next
    /// deploy) is protected: once it has a production environment. `Ok(None)`: no such service,
    /// `Err`: it couldn't be read.
    pub fn read_service_protected(&self, service: &str) -> std::result::Result<Option<bool>, String> {
        if known(self.store.service_any(service))?.is_none() {
            return Ok(None);
        }
        Ok(Some(known(self.store.environment(service, PRODUCTION))?.is_some()))
    }

    pub fn settings_changed(&self) {
        self.settings_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.hosts_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    async fn environment_view(self: &Arc<Self>, r: EnvRow) -> Result<Environment> {
        let summary = self.summary(&r).await?;
        let (instances, crash_loop, canary, scaling) = match self.lives.lock().get(&env_key(&r.service, &r.name)) {
            Some(l) => (
                l.instances().iter().map(|i| Instance { id: i.name.clone(), deployment: i.deployment.clone(), state: i.state(), started_at: i.started_at(), in_flight: i.in_flight() }).collect(),
                l.crash_loop(),
                l.canary().map(|(deployment, share)| crate::model::Canary { waiting: self.rollout_waits.lock().contains_key(&deployment), deployment, share }),
                l.scaling().map(|(backlog, wanted)| crate::model::Scaling { backlog, wanted }),
            ),
            None => (Vec::new(), None, None, None),
        };
        let domains = self.domains(&r.service, &r.name).await?;
        let sid = r.service.clone();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let svc = svc.for_env(&r).unwrap_or(svc);
        let next_run_at = match (&svc.run.schedule, &r.active) {
            (Some(sched), Some(_)) if svc.run.kind == RunType::Cron => crate::cron::Schedule::parse(sched, svc.run.timezone.as_deref()).ok().and_then(|s| s.next_after(code_sql::now_ms())),
            _ => None,
        };
        let gate = self.access(&r.service, &r.name).await?;
        let (private, signed_in, password) = (gate.is_some(), gate.as_ref().is_some_and(|a| a.signed_in), gate.as_ref().is_some_and(|a| a.password_hash.is_some()));
        let sso = gate.as_ref().and_then(|a| a.sso.clone());
        let preflight = gate.as_ref().map(|a| a.preflight.clone()).unwrap_or_default();
        let callers = gate.as_ref().map(|a| a.callers.clone()).unwrap_or_default();
        let webhook_paths = gate.as_ref().map(|a| a.webhooks.iter().map(|h| h.path.clone()).collect()).unwrap_or_default();
        let bypass_issuers = gate.as_ref().map(|a| a.bypass_issuers.clone()).unwrap_or_default();
        let (sid, e) = (r.service.clone(), r.name.clone());
        let waiting_for_ci = self.db(move |s| s.ci_waits()).await?.into_iter().find(|(w, _)| w.service == sid && w.env == e).map(|(w, _)| w.sha);
        let (sid, e) = (r.service.clone(), r.name.clone());
        let config = self.db(move |s| s.runtime_config(&sid, &e)).await?;
        let (sid, e) = (r.service.clone(), r.name.clone());
        let (udp_port, scheduled) = self.db(move |s| Ok((s.udp_port(&sid, &e)?, s.scheduled(&sid, &e)?))).await?;
        // Its own environment's references nobody is bound to: re-saved, they're bound. Not one
        // the next deploy binds on its own (never tried, and the audit log names who set it).
        let (sid, e) = (r.service.clone(), r.name.clone());
        let (unbound, tried) = self.db(move |s| Ok((s.unbound_references(&sid, &e)?, s.bind_tried(&sid, &e)?))).await?;
        let mut stuck = Vec::new();
        for (k, v) in unbound {
            if !(matches!(crate::model::secret_ref_env(&v), Some(Ok(e)) if e == r.name) && crate::model::secret_ref_folder_ok(&v, &r.service)) {
                continue;
            }
            if tried.get(&k) != Some(&v) {
                let (sid, e, n) = (r.service.clone(), r.name.clone(), k.clone());
                if self.db(move |s| s.variable_setter(&sid, &e, &n)).await?.is_some_and(|u| u.starts_with("usr_")) {
                    continue;
                }
            }
            stuck.push((k, v));
        }
        let mut notices = match stuck.is_empty() {
            true => Vec::new(),
            false => {
                let (until, now) = self.db(|s| Ok((s.unbound_refs_until()?, s.now()?))).await?;
                stuck.into_iter().map(|(k, v)| format!("{k} ({v}): {}", unbound_ref_notice(until, now))).collect()
            }
        };
        // What it starts with couldn't be read when this node loaded it.
        let loaded = self.lives.lock().get(&env_key(&r.service, &r.name)).cloned();
        if let Some(l) = loaded {
            let tpl = l.template();
            notices.extend(tpl.as_ref().and_then(|t| t.unread.as_ref().map(live::Unread::said)));
            notices.extend(l.unkept().then(|| live::unkept_said(tpl.is_some_and(|t| t.held))));
        }
        if r.egress.closed() {
            notices.extend(self.deps.runtime.network_notice(&closed_network_name(&svc.project, &r.name)));
        }
        let (sid, e) = (r.service.clone(), r.name.clone());
        let (own, branches, left_out, links) = self.db(move |s| Ok((s.env_data(&sid, &e)?, s.env_branches(&sid, &e)?, s.env_left_out(&sid, &e)?, s.links(&sid)?))).await?;
        let linked: Vec<LinkKind> = links.iter().map(|(k, _, _)| *k).collect();
        // A lasting environment's data: its own, or production's ([`Store::env_protected`]'s
        // reading of it; a preview's is roll previews' and production's is the databases).
        let lasting = r.name != PRODUCTION && !r.ephemeral;
        let data_kinds: BTreeSet<LinkKind> = linked.into_iter().filter(|k| *k != LinkKind::Service).collect();
        let shares_production_data = (lasting && !own && !data_kinds.is_empty()).then_some(true);
        let cannot_branch: Vec<String> = match shares_production_data.is_some() && !data_kinds.iter().any(|k| k.branches()) {
            true => data_kinds.iter().map(|k| k.as_str().to_string()).collect(),
            false => Vec::new(),
        };
        let data = match (own, branches) {
            // Each branch's id and name (never what it hands out): where the Data tab opens it.
            // `masked`: what [`Store::env_protected`] reads of it (review 37, nit 1); false is a
            // copy of production's data in the clear, an admin's.
            (true, branches) => Some(serde_json::json!({ "mode": "branch", "branches": branches.iter().map(|(k, rr, m)| {
                let kept: Value = serde_json::from_str(&m.kept).unwrap_or_default();
                let masked = store::branch_masked(&m.kept, self.deps.resources.mask_digest(&svc.project, *k, rr).ok().flatten().as_deref());
                let mut b = serde_json::json!({ "kind": k.as_str(), "ref": rr, "masked": masked });
                // Columns whose database hides more than the previews' rules: that stayed hidden.
                if let Some(columns) = kept["masked"].get("kept") {
                    b["masks_kept"] = columns.clone();
                }
                for f in ["id", "name"] {
                    if let Some(v) = kept.get(f).and_then(Value::as_str) {
                        b[if f == "id" { "branch" } else { "name" }] = Value::from(v);
                    }
                }
                b
            }).collect::<Vec<_>>(),
                // No copy of these: left out by the project's previews, or a branch that failed
                // (in roll previews' words; made again at the next deploy, which fails until then).
                "left_out": left_out.iter().filter(|n| !n.failed).map(|n| serde_json::json!({ "kind": n.kind.as_str(), "ref": n.r#ref, "why": n.why })).collect::<Vec<_>>(),
                "failed": left_out.iter().filter(|n| n.failed).map(|n| serde_json::json!({ "kind": n.kind.as_str(), "ref": n.r#ref, "error": n.why })).collect::<Vec<_>>() })),
            (false, _) => None,
        };
        // Where it runs, and where what it links is (as each product says; their `local` is here).
        let region_from = self.cfg.regions.of(&r.run, &svc.run).1;
        let region = summary.region.clone();
        let mut databases_in = Vec::new();
        for (kind, rr, _) in &links {
            if let Some(at) = self.deps.resources.region(*kind, rr).await {
                databases_in.push(crate::region::DataRegion { kind: *kind, r#ref: rr.clone(), region: self.cfg.regions.named(at) });
            }
        }
        let far_from_data = databases_in.iter().any(|d| d.region != region);
        let (egress_ips, egress_stable) = {
            let e = self.egress_ips();
            (e.ips.into_iter().map(|i| i.address).collect::<Vec<_>>(), e.stable)
        };
        let (sid, e) = (r.service.clone(), r.name.clone());
        let rotated = self.db(move |s| s.runtime_config_rotated(&sid, &e)).await?;
        let attack = self.attack(&r.service, &r.name).await?;
        let last_cold_start = self.lives.lock().get(&env_key(&r.service, &r.name)).and_then(|l| l.last_cold_start());
        let firewall_hits: Vec<u32> = match self.lives.lock().get(&env_key(&r.service, &r.name)) {
            Some(l) if !r.firewall.is_empty() => r.firewall.iter().map(|f| l.hits(f.fingerprint())).collect(),
            _ => Vec::new(),
        };
        Ok(Environment {
            summary,
            service: r.service.clone(),
            branch: r.branch.clone(),
            instances,
            domains,
            port: r.port,
            tcp: r.tcp_port.filter(|_| svc.run.tcp && svc.run.public && !private).map(|p| format!("{}:{p}", self.cfg.tcp_host)),
            udp: udp_port.filter(|_| svc.run.udp && svc.run.public && !private && !r.egress.closed()).map(|p| format!("{}:{p}", self.cfg.tcp_host)),
            private,
            signed_in,
            sso,
            last_cold_start,
            preflight,
            callers,
            webhook_paths,
            bypass_issuers,
            notices,
            password,
            next_run_at,
            schedules: self.schedule_states(&svc, &r).await,
            volume_used: match svc.run.volume {
                Some(_) => self.volume_usage(&r.service, &r.name).await.map(|(bytes, at)| crate::model::VolumeUsed { bytes, at }),
                None => None,
            },
            crash_loop,
            canary,
            run: r.run.clone(),
            hook: r.hook_hash.is_some(),
            follow_tag: r.follow_tag,
            deploy_tags: {
                let (sid, e) = (r.service.clone(), r.name.clone());
                self.db(move |s| s.deploy_tags(&sid, &e)).await.ok().flatten().map(|(p, _)| p)
            },
            redeploy_on_secrets: r.redeploy_on_secrets,
            traces: {
                let (sid, e) = (r.service.clone(), r.name.clone());
                self.db(move |s| s.trace_token(&sid, &e)).await.ok().flatten().is_some()
            },
            feedback: r.feedback,
            vitals: r.vitals,
            hsts: r.hsts.clone(),
            csp_reports: r.csp_reports,
            log_retention_days: r.log_retention_days.unwrap_or(crate::logs::KEEP_DAYS),
            keep_days: r.keep_days,
            approvals: r.approvals,
            // On the environment's own public name (the apps listener answers `/_roll/badge/` on any).
            badge_url: r.badge.then(|| format!("{}{}{}/{}.svg", self.url(&r.slug), crate::public::BADGE, r.service, r.name)),
            report: r.report,
            preview_host: {
                let (sid, e) = (r.service.clone(), r.name.clone());
                self.db(move |s| s.preview_host(&sid, &e)).await.ok().flatten()
            },
            maintenance: r.maintenance.clone().map(|m| crate::model::Maintenance { message: Some(m).filter(|m| !m.is_empty()) }),
            paused: r.paused,
            attack_mode: attack.mode,
            challenge_until: attack.until.filter(|u| *u > code_sql::now_ms()),
            credentials_ending: self.credentials_ending(&r.service, &r.name).await,
            held_after: r.held_by.clone().filter(|h| h != crate::deploy::MANUAL_HOLD && h != crate::deploy::PROTECTED_HOLD),
            held_why: (r.held_by.as_deref() == Some(crate::deploy::PROTECTED_HOLD)).then_some(crate::deploy::PROTECTED_HOLD_WHY),
            held: r.held_by.as_deref() == Some(crate::deploy::MANUAL_HOLD),
            pages: r.pages.clone(),
            allow_ips: r.allow_ips.clone(),
            rate_limit: r.rate_limit,
            firewall: r.firewall.clone(),
            firewall_hits,
            headers: r.headers.clone(),
            routes: r.routes.clone(),
            redirects: r.redirects.clone(),
            // A preview's are production's browser checks, run on each of its heads.
            check_states: if r.ephemeral {
                let sid = r.service.clone();
                let prod: Vec<crate::model::Check> = self.db(move |s| s.environment(&sid, "production")).await.map(|p| p.checks.into_iter().filter(|c| c.browser.is_some()).collect()).unwrap_or_default();
                self.check_states_of(&r.service, &r.name, &prod)
            } else {
                self.check_states_of(&r.service, &r.name, &r.checks)
            },
            checks: r.checks.clone(),
            preview_seed: self.preview_seed_of(&r).await,
            left_out: self.template_left_out(&svc, &r).await.ok().flatten().map(|why| crate::template_previews::Off::LeftOut(why).why()),
            restore_refused: self.restore_refused(&svc, &r).await,
            heartbeat_states: self.heartbeat_states_of(&r.service, &r.name, &r.heartbeats).await,
            heartbeats: r.heartbeats.clone(),
            split: r.split.clone(),
            mirror: r.mirror.clone(),
            snippets: r.snippets.clone(),
            config_version: config.as_ref().map(|(_, v)| *v),
            config_rotated_at: rotated,
            config: config.map(|(c, _)| c).filter(|c| !c.is_null()),
            pause_schedule: r.pause_schedule.clone(),
            frozen: r.freeze.as_ref().is_some_and(|f| f.on(code_sql::now_ms())),
            freeze: r.freeze.clone(),
            heartbeat_urls: Default::default(),
            region_from,
            databases_in,
            far_from_data,
            egress_ips,
            egress_stable,
            egress_source: if r.egress.closed() { "proxy" } else { "node" },
            egress_refused: if r.egress.closed() { self.deps.runtime.egress_refused(&closed_network_name(&svc.project, &r.name), &r.egress.hosts) } else { Vec::new() },
            intercepted: r.egress.closed().then(|| self.deps.runtime.intercepted(&closed_network_name(&svc.project, &r.name))).flatten(),
            data,
            shares_production_data,
            cannot_branch,
            scheduled: (!scheduled).then_some(false),
            closed_by: r.egress_by.as_ref().filter(|_| r.egress.closed()).map(|m| if m.is_empty() { Value::Null } else { Value::String(m.clone()) }),
            egress: r.egress.clone(),
            scaling,
            wait_for_ci: r.wait_for_ci,
            waiting_for_ci,
            build_closed: r.egress.closed(),
            base_updated: match r.active.clone() {
                // What the watch found for the live deployment (a newer one starts with nothing).
                Some(a) => {
                    let k = format!("base_moved:{}/{}", r.service, r.name);
                    let v: Option<Value> = self.db(move |s| s.get_state(&k)).await.ok().flatten().and_then(|v| serde_json::from_str(&v).ok());
                    v.filter(|v| v["deployment"] == a.as_str()).and_then(|v| serde_json::from_value(v["images"].clone()).ok()).unwrap_or_default()
                }
                None => Vec::new(),
            },
            created_at: r.created_at,
        })
    }

    /// `PUT …/environments/{env}`: make it (a preview environment, a staging one) or change its
    /// branch.
    /// A new generated name (`<hostname>.<domain>`): the old one stops answering at once, here
    /// and within a second on other nodes. Where custom domains' CNAMEs name it (no fixed
    /// `cname_target`), it's refused while the environment has any: they'd stop routing.
    async fn set_hostname(self: &Arc<Self>, service: &str, env: &str, h: &str) -> Result<()> {
        let (sid, e) = (service.to_string(), env.to_string());
        let (row, domains) = self.db(move |s| Ok((s.environment(&sid, &e)?, s.domains(&sid, &e)?))).await?;
        if row.slug == h {
            return Ok(());
        }
        if self.cfg.cname_target.is_none() && domains.iter().any(|d| d.kind == DomainKind::Custom) {
            return Err(Error::Conflict(format!("custom domains point at {}.{}: remove them first, or add them again after", row.slug, self.cfg.domain)));
        }
        let (sid, e, h2) = (service.to_string(), env.to_string(), h.to_string());
        self.db(move |s| s.set_slug(&sid, &e, &h2)).await?;
        self.changed(service);
        Ok(())
    }

    /// `GET …/environments/{env}/diff?from=`: how `env` differs from `from` (Railway's
    /// environment sync): its own variables' names missing here, extra here, or with another
    /// value (never a value; sealed ones can't be compared), and each setting that differs, with
    /// the `PUT …/environments/{env}` body that makes it `from`'s. The caller reads `from` too, and
    /// sees which values differ only with reveal on both (a value set here and compared would
    /// tell `from`'s). `allows`: what the request's grants say, every one of them (a person's
    /// token and the session it acts within: `api::may`); the operator's allows everything.
    pub async fn environment_diff(self: &Arc<Self>, service: &str, env: &str, from: &str, allows: impl Fn(&roll_auth::scope::Resource, roll_auth::scope::Action) -> bool) -> Result<Value> {
        if from == env {
            return Err(Error::BadRequest("from is another environment".into()));
        }
        let (to_env, from_env) = (self.environment(service, env).await?, self.environment(service, from).await?);
        let values;
        {
            let sid = service.to_string();
            let project = self.db(move |s| s.service(&sid)).await?.project;
            let on = |e: &str| roll_auth::scope::Resource { product: "apps".into(), id: Some(service.to_string()), project: Some(project.clone()), environment: Some(e.to_string()), protected: self.env_protected(service, e), ..Default::default() };
            if !allows(&on(from), roll_auth::scope::Action::Read) {
                return Err(Error::Forbidden(format!("comparing with {from} needs read on {from}")));
            }
            values = [from, env].iter().all(|e| allows(&on(e), roll_auth::scope::Action::Reveal));
        }
        let (sid, e, f) = (service.to_string(), env.to_string(), from.to_string());
        let (here, there, sealed_here, sealed_there) = self.db(move |s| Ok((s.variables(&sid, &e)?, s.variables(&sid, &f)?, s.sealed_variables(&sid, &e)?, s.sealed_variables(&sid, &f)?))).await?;
        let missing: Vec<Value> = there.keys().filter(|k| !here.contains_key(*k)).map(|k| json!({ "name": k, "sealed": sealed_there.contains(k) })).collect();
        let extra: Vec<&String> = here.keys().filter(|k| !there.contains_key(*k)).collect();
        let differ: Vec<&String> = here.iter().filter(|(k, v)| !sealed_here.contains(*k) && !sealed_there.contains(*k) && there.get(*k).is_some_and(|t| t != *v)).map(|(k, _)| k).collect();
        let (a, b) = (serde_json::to_value(&from_env).expect("JSON"), serde_json::to_value(&to_env).expect("JSON"));
        let mut settings = Vec::new();
        for k in crate::model::ENV_RUN_FIELDS {
            let (x, y) = (from_env.run.get(k).cloned().unwrap_or(Value::Null), to_env.run.get(k).cloned().unwrap_or(Value::Null));
            if x != y {
                settings.push(json!({ "field": format!("run.{k}"), "from": x, "to": y, "put": { "run": { k: x } } }));
            }
        }
        for k in ["wait_for_ci", "follow_tag", "redeploy_on_secrets", "traces", "vitals", "hsts", "csp_reports", "report", "egress", "allow_ips", "rate_limit", "firewall", "headers", "routes", "redirects", "checks", "log_retention_days", "keep_days", "approvals"] {
            let (x, y) = (a.get(k).cloned().unwrap_or(Value::Null), b.get(k).cloned().unwrap_or(Value::Null));
            if x != y {
                // An environment's `hsts: null` reads as none sent, where a PUT's null is the default.
                let put = if k == "hsts" && x.is_null() { json!(false) } else { x.clone() };
                settings.push(json!({ "field": k, "from": x, "to": y, "put": { k: put } }));
            }
        }
        for (k, x, y) in [("error", &from_env.pages.error, &to_env.pages.error), ("maintenance", &from_env.pages.maintenance, &to_env.pages.maintenance)] {
            if x != y {
                // Whether each has its own page (its HTML only in the body that copies it).
                settings.push(json!({ "field": format!("pages.{k}"), "from": x.is_some(), "to": y.is_some(), "put": { "pages": { k: x } } }));
            }
        }
        Ok(json!({
            "from": from,
            "to": env,
            "variables": { "missing": missing, "extra": extra, "differ": if values { json!(differ) } else { Value::Null } },
            "settings": settings,
        }))
    }

    /// The values of `names` in `from` for `PATCH …/variables {copy_from, copy}`: its own
    /// variables, never a sealed one (deploying the copy would read it, and that can take less
    /// than reading it where it is).
    pub async fn copied_variables(self: &Arc<Self>, service: &str, from: &str, names: &[String]) -> Result<BTreeMap<String, String>> {
        let (sid, f) = (service.to_string(), from.to_string());
        let (have, sealed) = self.db(move |s| {
            s.environment(&sid, &f)?;
            Ok((s.variables(&sid, &f)?, s.sealed_variables(&sid, &f)?))
        })
        .await?;
        let mut out = BTreeMap::new();
        for n in names {
            if sealed.contains(n) {
                return Err(Error::BadRequest(format!("{n} is sealed in {from}: set it here by hand")));
            }
            let v = have.get(n).ok_or_else(|| Error::BadRequest(format!("{n} isn't one of {from}'s own variables")))?;
            out.insert(n.clone(), v.clone());
        }
        Ok(out)
    }

    /// [`mcp_env::check_env`] for a service by id (one that isn't there is left to the caller's 404).
    pub(crate) async fn refuse_mcp_env(self: &Arc<Self>, service: &str, env: &str) -> Result<()> {
        let sid = service.to_string();
        match self.db(move |s| s.service(&sid)).await {
            Ok(row) => mcp_env::check_env(&row.name, env),
            Err(Error::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn put_environment(self: &Arc<Self>, service: &str, env: &str, body: Value) -> Result<Environment> {
        self.put_environment_by(service, env, body, None).await
    }

    /// [`Apps::put_environment`], `by` the person asking (who an egress change is recorded as:
    /// a closed environment's placeholders are made by them).
    pub async fn put_environment_by(self: &Arc<Self>, service: &str, env: &str, body: Value, by: Option<String>) -> Result<Environment> {
        self.refuse_mcp_env(service, env).await?;
        let o = body.as_object().cloned().unwrap_or_default();
        only_fields(&o, &["branch", "ephemeral", "access", "variables_from", "wait_for_ci", "run", "follow_tag", "redeploy_on_secrets", "feedback", "maintenance", "pages", "allow_ips", "rate_limit", "firewall", "headers", "routes", "redirects", "checks", "heartbeats", "split", "mirror", "snippets", "config", "freeze", "pause_schedule", "paused", "held", "hostname", "traces", "egress", "vitals", "report", "preview_host", "log_retention_days", "keep_days", "approvals", "badge", "closed_by", "data", "scheduled", "attack_mode", "challenge_until", "preflight", "deploy_tags", "hsts", "csp_reports", "untrusted"])?;
        // The new settings are checked before anything is written: a 400 changes nothing.
        let hostname = match o.get("hostname") {
            None | Some(Value::Null) => None,
            Some(Value::String(h)) => {
                crate::model::check_slug(h)?;
                Some(h.clone())
            }
            Some(_) => return Err(Error::BadRequest("hostname is the environment's name on the roll domain".into())),
        };
        // Hold deploys (`true`: pushes, hooks and tag moves build to `ready` for a person to put
        // live) or resume them (`false`: a person's hold, or a rollback's).
        let hold = match o.get("held") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(Error::BadRequest("held is true (deploys wait for a person) or false (they resume)".into())),
        };
        let paused = match o.get("paused") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(Error::BadRequest("paused is a boolean".into())),
        };
        // A rollback with its data stops what writes to the databases until it's done: nothing
        // starts it again before then.
        if paused == Some(false) {
            self.refuse_data_rollback(service, env, "resuming it").await?;
        }
        if o.get("scheduled") == Some(&Value::Bool(true)) {
            self.refuse_data_rollback(service, env, "turning its schedules on").await?;
        }
        // CORS preflights to these paths reach the app past its gate (Vercel's OPTIONS Allowlist);
        // on its own, so setting it never resends the access's secrets.
        let preflight: Option<Vec<String>> = match o.get("preflight") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(v) => {
                let p: Vec<String> = serde_json::from_value(v.clone()).map_err(|_| Error::BadRequest("preflight is paths (/api/*), or null".into()))?;
                if p.len() > crate::model::MAX_PREFLIGHT || p.iter().any(|x| !x.starts_with('/') || x.len() > 512 || x.strip_suffix('*').unwrap_or(x).contains('*')) {
                    return Err(Error::BadRequest(format!("preflight is at most {} paths, each starting with / (`*` only at its end)", crate::model::MAX_PREFLIGHT)));
                }
                Some(p)
            }
        };
        // Attack mode: when it goes on by itself, and on by hand until a time (null: off).
        let attack_mode: Option<Option<crate::attack_mode::AttackMode>> = match o.get("attack_mode") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let m: crate::attack_mode::AttackMode = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("attack_mode: {e}")))?;
                m.check()?;
                Some(Some(m))
            }
        };
        let challenge_until: Option<Option<i64>> = match o.get("challenge_until") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => match v.as_i64() {
                Some(t) if t > code_sql::now_ms() && t <= code_sql::now_ms() + crate::attack_mode::MAX_AHEAD_MS => Some(Some(t)),
                _ => return Err(Error::BadRequest("challenge_until is a time (unix ms) within the next 24 hours, or null to end it".into())),
            },
        };
        // One DNS label under the project's preview domain, or null.
        let preview_label: Option<Option<String>> = match o.get("preview_host") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(l)) if l.len() <= 63 && !l.is_empty() && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') => Some(Some(l.clone())),
            Some(_) => return Err(Error::BadRequest("preview_host is one DNS label (lowercase letters, digits and -, at most 63), or null".into())),
        };
        // Maintenance: true or {message?} turns it on, false or null off.
        let maintenance: Option<Option<String>> = match o.get("maintenance") {
            None => None,
            Some(Value::Null | Value::Bool(false)) => Some(None),
            Some(Value::Bool(true)) => Some(Some(String::new())),
            Some(Value::Object(m)) => {
                if let Some(k) = m.keys().find(|k| k.as_str() != "message") {
                    return Err(Error::BadRequest(format!("maintenance.{k} isn't a field")));
                }
                match m.get("message") {
                    None | Some(Value::Null) => Some(Some(String::new())),
                    Some(Value::String(t)) if t.chars().count() <= 500 => Some(Some(t.trim().to_string())),
                    Some(_) => return Err(Error::BadRequest("maintenance.message is at most 500 characters".into())),
                }
            }
            Some(_) => return Err(Error::BadRequest("maintenance is true, {message?} or false".into())),
        };
        // Its own pages: each field HTML (at most 64 KiB) or null for roll's; the rest stay.
        let pages_patch = match o.get("pages") {
            None => None,
            Some(Value::Object(p)) => {
                if let Some(k) = p.keys().find(|k| !matches!(k.as_str(), "error" | "maintenance")) {
                    return Err(Error::BadRequest(format!("pages.{k} isn't a page (error, maintenance)")));
                }
                for (k, v) in p {
                    match v {
                        Value::Null => {}
                        Value::String(h) if !h.trim().is_empty() && h.len() <= crate::model::PAGE_MAX => {}
                        _ => return Err(Error::BadRequest(format!("pages.{k} is HTML of at most 64 KiB, or null for roll's"))),
                    }
                }
                Some(p.clone())
            }
            Some(_) => return Err(Error::BadRequest("pages is {error?, maintenance?}".into())),
        };
        // Who gets in through its public names: networks (`a.b.c.d/n`, a bare address), or
        // null / [] for anyone.
        let allow_ips = match o.get("allow_ips") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(Value::Array(a)) if a.len() <= 100 => Some(a.iter().map(crate::model::ip_rule).collect::<Result<Vec<_>>>()?),
            Some(_) => return Err(Error::BadRequest("allow_ips is at most 100 networks, or null".into())),
        };
        let rate_limit = match o.get("rate_limit") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let l: crate::model::RateLimit = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("rate_limit is {{per_minute, burst?}} or null: {e}")))?;
                l.check()?;
                Some(Some(l))
            }
        };
        let firewall = match o.get("firewall") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(Value::Array(a)) if a.len() <= crate::model::MAX_FIREWALL_RULES => Some(
                a.iter()
                    .map(|r| serde_json::from_value::<crate::model::FirewallRule>(r.clone()).map_err(|e| Error::BadRequest(format!("firewall: {e}"))).and_then(crate::model::FirewallRule::check))
                    .collect::<Result<Vec<_>>>()?,
            ),
            Some(_) => return Err(Error::BadRequest(format!("firewall is at most {} rules, or null", crate::model::MAX_FIREWALL_RULES))),
        };
        let headers = match o.get("headers") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(Value::Array(a)) if a.len() <= crate::model::MAX_HEADER_RULES => Some(
                a.iter()
                    .map(|r| serde_json::from_value::<crate::model::HeaderRule>(r.clone()).map_err(|e| Error::BadRequest(format!("headers: {e}"))).and_then(crate::model::HeaderRule::check))
                    .collect::<Result<Vec<_>>>()?,
            ),
            Some(_) => return Err(Error::BadRequest(format!("headers is at most {} rules, or null", crate::model::MAX_HEADER_RULES))),
        };
        // Paths another service of the project answers: each named service must be there (and
        // not this one: it would answer itself).
        let routes = match o.get("routes") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(Value::Array(a)) if a.len() <= crate::model::MAX_ROUTES => {
                let rs = a
                    .iter()
                    .map(|r| serde_json::from_value::<crate::model::Route>(r.clone()).map_err(|e| Error::BadRequest(format!("routes: {e}"))).and_then(crate::model::Route::check))
                    .collect::<Result<Vec<_>>>()?;
                for r in &rs {
                    match self.project_service(service, &r.service).await {
                        Some(id) if id == service => return Err(Error::BadRequest(format!("routes: {} is this service", r.service))),
                        Some(_) => {}
                        None => return Err(Error::BadRequest(format!("routes: the project has no service named {}", r.service))),
                    }
                }
                Some(rs)
            }
            Some(_) => return Err(Error::BadRequest(format!("routes is at most {} routes, or null", crate::model::MAX_ROUTES))),
        };
        // Uptime checks: unique names, at most MAX_CHECKS.
        // Paused by the clock: weekly windows, as a freeze's.
        let pause_schedule = match o.get("pause_schedule") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let p: crate::freeze::PauseSchedule = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("pause_schedule: {e}")))?;
                p.check()?;
                Some(Some(p))
            }
        };
        // Runtime config: values its instances read without a deploy (null: none).
        let config = match o.get("config") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v @ Value::Object(m)) => {
                let key = |k: &str| (1..=128).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
                if m.len() > 200 || v.to_string().len() > 64 << 10 || !m.keys().all(|k| key(k)) {
                    return Err(Error::BadRequest("config is an object of at most 200 keys (letters, digits, _ . -; up to 128 each), 64 KiB in all".into()));
                }
                Some(Some(v.clone()))
            }
            Some(_) => return Err(Error::BadRequest("config is an object (or null)".into())),
        };
        // Snippets: HTML of its own in every page (null or []: none).
        let redirects = match o.get("redirects") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(t)) if t.trim().is_empty() => Some(None),
            Some(Value::String(t)) => {
                crate::site_rules::EnvRedirects::check(t).map_err(Error::BadRequest)?;
                Some(Some(t.clone()))
            }
            Some(_) => return Err(Error::BadRequest("redirects is _redirects lines as a string, or null".into())),
        };
        let snippets = match o.get("snippets") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(v) => {
                let all: Vec<crate::model::Snippet> = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("snippets: {e}")))?;
                crate::model::Snippet::check(&all)?;
                Some(all)
            }
        };
        // Traffic mirroring: another environment of this service, as a split names one.
        let mirror = match o.get("mirror") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let m: crate::model::Split = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("mirror: {e}")))?;
                if !(1..=100).contains(&m.percent) || m.environment == env {
                    return Err(Error::BadRequest("mirror is {environment: another environment, percent: 1–100}".into()));
                }
                self.check_split_target(service, env, &m.environment, "mirror").await?;
                Some(Some(m))
            }
        };
        // A deploy freeze: on until lifted, until a time, or in weekly windows.
        let freeze = match o.get("freeze") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let f: crate::freeze::Freeze = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("freeze: {e}")))?;
                f.check()?;
                Some(Some(f))
            }
        };
        // A split test: another deployed-or-not environment of this service, never itself.
        let split = match o.get("split") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let sp: crate::model::Split = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("split: {e}")))?;
                if !(1..=99).contains(&sp.percent) {
                    return Err(Error::BadRequest("split.percent is 1–99".into()));
                }
                if sp.environment == env {
                    return Err(Error::BadRequest("split.environment is another environment".into()));
                }
                self.check_split_target(service, env, &sp.environment, "split").await?;
                Some(Some(sp))
            }
        };
        // Heartbeats: kept ones keep their tokens; a new one's token is in this answer, once.
        let heartbeats = match o.get("heartbeats") {
            None => None,
            Some(v) => {
                let (sid, e) = (service.to_string(), env.to_string());
                let current = self.db(move |s| s.environment(&sid, &e)).await.map(|r| r.heartbeats).unwrap_or_default();
                Some(self.heartbeats_of(v, &current)?)
            }
        };
        let checks = match o.get("checks") {
            None => None,
            Some(Value::Null) => Some(Vec::new()),
            Some(Value::Array(a)) if a.len() <= crate::model::MAX_CHECKS => {
                let cs = a
                    .iter()
                    .map(|c| serde_json::from_value::<crate::model::Check>(c.clone()).map_err(|e| Error::BadRequest(format!("checks: {e}"))).and_then(crate::model::Check::check))
                    .collect::<Result<Vec<_>>>()?;
                if cs.iter().enumerate().any(|(i, c)| cs[..i].iter().any(|o| o.name == c.name)) {
                    return Err(Error::BadRequest("checks: names are unique".into()));
                }
                // A TCP service's checks connect to its port; another's are HTTP.
                if !cs.is_empty() {
                    let sid = service.to_string();
                    let tcp = self.db(move |s| s.service(&sid)).await?.run.tcp;
                    if cs.iter().any(|c| c.tcp != tcp) {
                        return Err(Error::BadRequest(if tcp { "checks: a TCP service's checks are TCP checks (tcp: true, no path)" } else { "checks: a TCP check (tcp) is a TCP service's" }.into()));
                    }
                }
                Some(cs)
            }
            Some(_) => return Err(Error::BadRequest(format!("checks is at most {} checks, or null", crate::model::MAX_CHECKS))),
        };
        // What its code may reach: `{mode: "roll", hosts?}` closes its network, null or
        // `{mode: "open"}` opens it.
        let egress = match o.get("egress") {
            None => None,
            Some(Value::Null) => Some(crate::model::Egress::default()),
            Some(v) => Some(serde_json::from_value::<crate::model::Egress>(v.clone()).map_err(|e| Error::BadRequest(format!("egress is {{mode: \"roll\" | \"open\", hosts?}} or null: {e}")))?.check()?),
        };
        if egress.as_ref().is_some_and(crate::model::Egress::closed) && !self.deps.runtime.closes_egress() {
            return Err(Error::Conflict("egress \"roll\" needs a runtime that can close an environment's network (Docker on this host); this node's can't".into()));
        }
        // Who a closed environment's placeholders are made by, named by the operator's caller (roll
        // previews: its rules' maker); null, no one (its bound keys withheld). With egress only.
        let closed_by = match o.get("closed_by") {
            None => None,
            _ if egress.is_none() => return Err(Error::BadRequest("closed_by goes with egress".into())),
            Some(Value::Null) => Some(String::new()),
            Some(Value::String(m)) if (m.starts_with("usr_") || m.starts_with("token:")) && m.len() <= 128 && !m.contains(char::is_whitespace) => Some(m.clone()),
            Some(_) => return Err(Error::BadRequest("closed_by is a person (usr_…), a token (token:…) or null".into())),
        };
        let by = closed_by.or(by);
        // Data of its own (`"branch"`): a branch of each database it links, never production's;
        // production's data is the databases themselves, and a preview's is roll previews'.
        // `"none"` (or null): production's, which `PUT` asks production's check for.
        let data = match o.get("data") {
            None => None,
            Some(Value::Null) => Some(false),
            Some(Value::String(d)) if d == "none" => Some(false),
            Some(Value::String(d)) if d == "branch" => Some(true),
            Some(_) => return Err(Error::BadRequest("data is \"branch\" (a branch of each database it links) or \"none\" (production's own, shared)".into())),
        };
        if o.get("ephemeral") == Some(&Value::Bool(true)) && env == PRODUCTION {
            let sid = service.to_string();
            if self.db(move |s| s.service(&sid)).await?.template.is_some() {
                return Err(Error::BadRequest("a template's production isn't ephemeral: an ephemeral environment of a template is a preview's throwaway database (never backed up)".into()));
            }
        }
        if data == Some(true) && (env == "production" || o.get("ephemeral") == Some(&Value::Bool(true))) {
            return Err(Error::BadRequest("data: production's is the databases themselves, and a preview's is roll previews' to branch".into()));
        }
        let branch = match o.get("branch") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(b)) if !b.is_empty() && b.len() <= 200 && !b.contains("..") => Some(Some(b.clone())),
            Some(_) => return Err(Error::BadRequest("branch is a branch name or null".into())),
        };
        let ephemeral = match o.get("ephemeral") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(Error::BadRequest("ephemeral is a boolean".into())),
        };
        // Whether a preview's code is from outside the repo, as roll previews says it (the
        // operator's only), whatever its access: what `access.untrusted` says too.
        let untrusted = match o.get("untrusted") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(_)) if !env.starts_with("pv-") => return Err(Error::BadRequest("untrusted is a preview's (a pv- environment roll previews makes)".into())),
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(Error::BadRequest("untrusted is a boolean".into())),
        };
        // A private environment: its hostname answers only visitors with the token (a preview's
        // link), people signed in to roll who may open the project (`signed_in`), or either.
        // `bypass_sha256`: an automation's secret (a CI run's end-to-end tests), only its SHA-256.
        let access: Option<Option<Access>> = match o.get("access") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Object(a)) => {
                if let Some(k) = a.keys().find(|k| !["token", "bypass_sha256", "signed_in", "password", "sso", "callers", "webhooks", "key_sha256", "untrusted", "bypass_issuers"].contains(&k.as_str())) {
                    return Err(Error::BadRequest(format!("access.{k} isn't a field")));
                }
                let signed_in = match a.get("signed_in") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(Error::BadRequest("access.signed_in is a boolean".into())),
                };
                // A password visitors type (Vercel's password protection): its hash only (argon2id; PBKDF2 in a FIPS build).
                let password = match a.get("password") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(p)) if (8..=200).contains(&p.chars().count()) => Some(p.as_str()),
                    Some(_) => return Err(Error::BadRequest("access.password is 8–200 characters".into())),
                };
                // People a provider vouches for, roll's or not.
                let sso = match a.get("sso") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(serde_json::from_value::<crate::model::Sso>(v.clone()).map_err(|e| Error::BadRequest(format!("access.sso: {e}")))?.check()?),
                };
                if sso.is_some() && self.visitor_sign_in.get().is_none() {
                    return Err(Error::Conflict("signing visitors in through a provider needs roll's accounts on this node".into()));
                }
                // Other services of the project, with roll's token for them.
                let callers: Vec<String> = match a.get("callers") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| Error::BadRequest("access.callers is services (a name or id, `/env` to name one environment)".into()))?,
                };
                let label = |s: &str| !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
                if callers.len() > crate::model::MAX_CALLERS || callers.iter().any(|c| !c.split_once('/').map_or(label(c), |(s, e)| label(s) && label(e))) {
                    return Err(Error::BadRequest(format!("access.callers is at most {} services: a name or id, `/env` to name one of its environments", crate::model::MAX_CALLERS)));
                }
                let token = match a.get("token") {
                    None | Some(Value::Null) if signed_in || password.is_some() || sso.is_some() || !callers.is_empty() => None,
                    Some(Value::String(t)) if (20..=200).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) => Some(t.as_str()),
                    _ => return Err(Error::BadRequest("access.token is 20–200 of A-Z, a-z, 0-9, - and _ (or access.signed_in is true, or there's a password or sso)".into())),
                };
                if signed_in && self.cfg.web_url.is_none() {
                    return Err(Error::Conflict("signing in needs roll's dashboard address on this node (web_url)".into()));
                }
                let bypass = match a.get("bypass_sha256") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(h)) if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => Some(h.to_ascii_lowercase()),
                    Some(_) => return Err(Error::BadRequest("access.bypass_sha256 is a SHA-256 in hex".into())),
                };
                // A preview's webhook URLs (roll previews' `roll_hook`): one exact path each, only on
                // a preview (ephemeral) environment, the tokens' SHA-256 only.
                let webhooks: Vec<crate::model::HookUrl> = match a.get("webhooks") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| Error::BadRequest("access.webhooks is [{path, token_sha256}]".into()))?,
                };
                let path_ok = |p: &str| p.starts_with('/') && p.len() <= 512 && !p.contains(['?', '#', '%', '\\']) && !p.split('/').any(|s| s == "." || s == "..") && p.bytes().all(|b| b.is_ascii_graphic());
                if webhooks.len() > crate::model::MAX_HOOK_URLS || webhooks.iter().any(|h| !path_ok(&h.path) || h.token_hash.len() != 64 || !h.token_hash.bytes().all(|b| b.is_ascii_hexdigit())) {
                    return Err(Error::BadRequest(format!("access.webhooks is at most {} of {{path: an absolute path (no query, no . or .., no %), token_sha256: a SHA-256 in hex}}", crate::model::MAX_HOOK_URLS)));
                }
                let webhooks: Vec<crate::model::HookUrl> = webhooks.into_iter().map(|h| crate::model::HookUrl { path: h.path, token_hash: h.token_hash.to_ascii_lowercase() }).collect();
                // roll previews' `pv-` environments only (the gate honours them nowhere else, whatever
                // `ephemeral` says later).
                if !webhooks.is_empty() && !env.starts_with("pv-") {
                    return Err(Error::BadRequest("access.webhooks is a preview's (a pv- environment roll previews makes)".into()));
                }
                let (sid, e) = (service.to_string(), env.to_string());
                let stored = self.db(move |s| s.access(&sid, &e)).await.ok().flatten();
                // The password it has already, sent again (a client that sends its whole `access`
                // with every PUT: Terraform, the dashboard's form), keeps its hash: visitors'
                // sessions are signed over it, and only a new password ends them.
                let password_hash = match (password, stored.as_ref().and_then(|a| a.password_hash.as_deref())) {
                    (None, _) => None,
                    (Some(p), Some(h)) if crate::password::verify(p, h).await? => Some(h.to_string()),
                    (Some(p), _) => Some(crate::password::hash(p).await?.map_err(Error::Internal)?),
                };
                // A preview's key (`ROLL_PREVIEW_KEY`, its services calling each other) and whether
                // its code is from outside the repo: roll previews' (the API lets only the operator
                // send them), a `pv-` environment's only. Left out, what it had stays (a client
                // sending the rest of `access` again never drops them); null clears the key.
                if !env.starts_with("pv-") && (a.contains_key("key_sha256") || a.contains_key("untrusted") || a.contains_key("bypass_issuers")) {
                    return Err(Error::BadRequest("access.key_sha256, access.untrusted and access.bypass_issuers are a preview's (a pv- environment roll previews makes)".into()));
                }
                let key_hash = match a.get("key_sha256") {
                    None => stored.as_ref().and_then(|a| a.key_hash.clone()),
                    Some(Value::Null) => None,
                    Some(Value::String(h)) if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => Some(h.to_ascii_lowercase()),
                    Some(_) => return Err(Error::BadRequest("access.key_sha256 is a SHA-256 in hex".into())),
                };
                let untrusted = match a.get("untrusted") {
                    None => untrusted.unwrap_or_else(|| stored.as_ref().is_some_and(|a| a.untrusted)),
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(Error::BadRequest("access.untrusted is a boolean".into())),
                };
                // CI's issuers (roll previews' `bypass_issuers`, each subject resolved for this
                // preview), roll previews' too: left out, what it had stays; null clears them.
                let bypass_issuers = match a.get("bypass_issuers") {
                    None => stored.as_ref().map(|a| a.bypass_issuers.clone()).unwrap_or_default(),
                    Some(Value::Null) => Vec::new(),
                    Some(v) => {
                        let list: Vec<crate::model::BypassIssuer> = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("access.bypass_issuers is [{{issuer, audience, subject, claims?}}]: {e}")))?;
                        if list.len() > crate::model::MAX_BYPASS_ISSUERS || list.iter().enumerate().any(|(i, b)| list[..i].iter().any(|o| o.issuer == b.issuer && o.subject == b.subject)) {
                            return Err(Error::BadRequest(format!("access.bypass_issuers is at most {} issuers, each issuer and subject once", crate::model::MAX_BYPASS_ISSUERS)));
                        }
                        for b in &list {
                            b.check().map_err(Error::BadRequest)?;
                        }
                        list
                    }
                };
                // A new way in keeps the paths whose preflights pass (`preflight`, set on its own).
                let preflight = stored.map(|a| a.preflight).unwrap_or_default();
                Some(Some(Access { token_hash: token.map(crate::public::token_hash), bypass_hash: bypass, signed_in, password_hash, sso, preflight, callers, webhooks, key_hash, untrusted, bypass_issuers }))
            }
            Some(_) => return Err(Error::BadRequest("access is {token?, signed_in?, password?, sso?, callers?, bypass_sha256?, bypass_issuers?} or null".into())),
        };
        // A new environment may start with another's variables (cloning staging from production).
        let variables_from = match o.get("variables_from") {
            None | Some(Value::Null) => None,
            Some(Value::String(f)) if f != env => Some(f.clone()),
            Some(_) => return Err(Error::BadRequest("variables_from is another environment's name".into())),
        };
        let (sid, e) = (service.to_string(), env.to_string());
        let existed = self.db(move |s| s.environment_if(&sid, &e)).await?.is_some();
        let copied = match (&variables_from, existed) {
            (Some(f), false) => {
                let (sid, f) = (service.to_string(), f.clone());
                // Not the sealed ones (Railway's): deploying the copy would read them, and that
                // can take less than deploying where they are.
                Some(self.db(move |s| {
                    s.environment(&sid, &f)?;
                    let sealed = s.sealed_variables(&sid, &f)?;
                    Ok(s.variables(&sid, &f)?.into_iter().filter(|(k, _)| !sealed.contains(k)).collect::<BTreeMap<_, _>>())
                })
                .await?)
            }
            _ => None,
        };
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        // The Git tags it deploys (Cloud Build's tag triggers): a Git URL service's, from its hook.
        // The tags already there are read now, before anything is written (a host that doesn't
        // answer is a 400 that changes nothing), and kept as seen: only one made from now on deploys.
        let deploy_tags: Option<Option<(String, Vec<String>)>> = match o.get("deploy_tags") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(p)) => {
                crate::tags::check_tag_pattern(p).map_err(Error::BadRequest)?;
                let Source::Git { url, .. } = &svc.source else {
                    return Err(Error::BadRequest("deploy_tags is for a Git URL service (its repository's hook sends the tags)".into()));
                };
                let refs = self.git_remote(service, url).await.ls_refs().await.map_err(|e| Error::BadRequest(format!("its repository's tags couldn't be read: {e:#}")))?;
                let seen: Vec<String> = refs.refs.iter().filter_map(|r| r.name.strip_prefix("refs/tags/")).filter(|t| crate::tags::tag_matches(p, t)).map(str::to_string).collect();
                if seen.len() > crate::tags::MAX_SEEN {
                    return Err(Error::BadRequest(format!("{p} matches {} tags already: narrow it (at most {})", seen.len(), crate::tags::MAX_SEEN)));
                }
                Some(Some((p.clone(), seen)))
            }
            Some(_) => return Err(Error::BadRequest("deploy_tags is a tag pattern like v*, or null".into())),
        };
        let pname = {
            let this = self.clone();
            let p = svc.project.clone();
            tokio::task::spawn_blocking(move || this.project_name(&p)).await.map_err(|e| Error::Internal(e.to_string()))??
        };
        // The rest checked before anything is written too (a 400 changes nothing): run, the
        // switches, against the environment as it is (or will be made).
        let (sid, e) = (service.to_string(), env.to_string());
        let existing = self.db(move |s| s.environment(&sid, &e)).await.ok();
        if let Some(patch) = o.get("run") {
            let Value::Object(p) = patch else { return Err(Error::BadRequest("run is an object".into())) };
            if let Some(k) = p.keys().find(|k| !crate::model::ENV_RUN_FIELDS.contains(&k.as_str())) {
                return Err(Error::BadRequest(format!("run.{k} is the service's; an environment sets {}", crate::model::ENV_RUN_FIELDS.join(", "))));
            }
            if let Some(mut row) = existing.clone() {
                for (k, v) in p {
                    if v.is_null() {
                        row.run.remove(k);
                    } else {
                        row.run.insert(k.clone(), v.clone());
                    }
                }
                let fits = svc.for_env(&row).map_err(|e| Error::BadRequest(e.to_string().replace("no longer fit", "don't fit")))?;
                if p.contains_key("cpu") || p.contains_key("max_instances") {
                    self.cfg.check_run(&fits.run)?;
                }
            }
            if p.get("region").is_some_and(|r| !r.is_null()) {
                let run = Run::default().merged(Some(&json!({ "region": p["region"] })))?;
                self.cfg.check_run(&run)?;
            }
        }
        for k in ["feedback", "follow_tag", "wait_for_ci", "redeploy_on_secrets", "traces", "vitals", "csp_reports", "report", "badge"] {
            if !matches!(o.get(k), None | Some(Value::Null | Value::Bool(_))) {
                return Err(Error::BadRequest(format!("{k} is a boolean")));
            }
        }
        // 7, 30 or 90 days (null: the default 7); a preview keeps a week.
        let retention = match o.get("log_retention_days") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => match v.as_u64() {
                Some(d @ (7 | 30 | 90)) => Some(Some(d as u32)),
                _ => return Err(Error::BadRequest("log_retention_days is 7, 30 or 90".into())),
            },
        };
        if retention.flatten().is_some_and(|d| d != crate::logs::KEEP_DAYS) && ephemeral.unwrap_or(existing.as_ref().is_some_and(|r| r.ephemeral)) {
            return Err(Error::BadRequest("a preview's logs are kept 7 days".into()));
        }
        // Days its deployments stay to roll back to past the newest ones (null: only those).
        let keep_days = match o.get("keep_days") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => match v.as_u64() {
                Some(d @ 1..=90) => Some(Some(d as u32)),
                _ => return Err(Error::BadRequest("keep_days is 1–90 (null: only the newest deployments)".into())),
            },
        };
        // Strict-Transport-Security: its own, `false` (none sent) or null (the default). The
        // outer None: not given; then None the default, Some(None) off.
        let hsts: Option<Option<Option<crate::model::Hsts>>> = match o.get("hsts") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Bool(false)) => Some(Some(None)),
            Some(v @ Value::Object(_)) => {
                let h: crate::model::Hsts = serde_json::from_value(v.clone()).map_err(|e| Error::BadRequest(format!("hsts is {{max_age, include_subdomains?, preload?}}, false or null: {e}")))?;
                h.check()?;
                Some(Some(Some(h)))
            }
            Some(_) => return Err(Error::BadRequest("hsts is {max_age, include_subdomains?, preload?}, false (none sent) or null (the default)".into())),
        };
        // Approvals from people other than a deployment's author before it goes live: 0–3.
        let approvals = match o.get("approvals") {
            None => None,
            Some(Value::Null) => Some(0),
            Some(v) => match v.as_u64() {
                Some(n @ 0..=3) => Some(n as u32),
                _ => return Err(Error::BadRequest("approvals is 0–3 people".into())),
            },
        };
        if approvals.is_some_and(|n| n > 0) && ephemeral.unwrap_or(existing.as_ref().is_some_and(|r| r.ephemeral)) {
            return Err(Error::BadRequest("a preview's deploys need no approvals".into()));
        }
        if o.get("traces") == Some(&Value::Bool(true)) && self.cfg.otlp_base.is_none() {
            return Err(Error::Conflict("traces aren't set up on this node (no OTLP address)".into()));
        }
        if o.get("feedback") == Some(&Value::Bool(true)) && !ephemeral.unwrap_or(existing.as_ref().is_some_and(|r| r.ephemeral)) {
            return Err(Error::BadRequest("feedback is for a preview environment (ephemeral)".into()));
        }
        if o.get("follow_tag") == Some(&Value::Bool(true)) && !matches!(&svc.source, Source::Image { image } if !image.contains('@')) {
            return Err(Error::BadRequest("follow_tag is for an image service whose image has a tag (not a digest)".into()));
        }
        // Only a roll code repo's pushes wait for their commit's checks (its statuses are roll's).
        // A roll code repo's checks are roll's; a Git URL's are GitHub's, read through roll's
        // GitHub App once the service is connected to it.
        // GitLab's and Bitbucket's with the service's Git login.
        let readable = match &svc.source {
            Source::Git { url, .. } => self.github_for(&svc.id, url).await.is_some() || (crate::ci_hosts::host_of(url).is_some() && self.git_remote(&svc.id, url).await.login().is_some()),
            _ => false,
        };
        if o.get("wait_for_ci") == Some(&Value::Bool(true)) && !matches!(&svc.source, Source::Repo { .. }) && !readable {
            return Err(Error::BadRequest("wait_for_ci is for a roll code repo's service, a Git URL service on roll's GitHub App (PUT …/github), or one on GitLab or Bitbucket with a Git login: another Git host's checks aren't roll's to read (deploy from the workflow after its tests instead: sdk/apps-github-action, with the environment's branch unset)".into()));
        }
        // A name another environment has is refused before anything is made or changed.
        if let Some(h) = hostname.clone() {
            let (sid, e) = (service.to_string(), env.to_string());
            if self.db(move |s| s.environment_by_slug(&h)).await?.is_some_and(|r| r.service != sid || r.name != e) {
                return Err(Error::Refused(Code::NameTaken, format!("{} is taken", hostname.as_deref().unwrap_or(""))));
            }
        }
        // A preview's database left out (no passwords, no volume) isn't kept as it is: it would be
        // a lasting database that never got its passwords. Refused before anything is written.
        if ephemeral == Some(false) && existed && svc.template.is_some() {
            let (sid, e) = (service.to_string(), env.to_string());
            let row = self.db(move |s| s.environment(&sid, &e)).await?;
            if let Some(why) = self.template_left_out(&svc, &row).await? {
                return Err(Error::Conflict(format!("{env} of {} is a preview's database left out ({why}): it has no passwords or volume of its own, so it isn't kept; {}, then keep it", svc.name, template_previews::RETRIED)));
            }
        }
        // A new preview's databases (one for each template it links) within the project's cap,
        // refused before anything is made. A template's own is counted in the write that makes it.
        if !existed && ephemeral == Some(true) && svc.template.is_none() {
            let mut more = 0;
            for (t, _) in self.linked_templates(&svc).await? {
                let (tid, e) = (t.id.clone(), env.to_string());
                more += usize::from(self.db(move |s| s.environment_if(&tid, &e)).await?.is_none());
            }
            self.template_preview_room(&svc.project, more).await?;
        }
        // Untrusted now: what was seeded into the preview while it was trusted goes first, before
        // this PUT makes or changes its own environment (it may be one of them: made again, empty).
        if untrusted.or_else(|| o.get("access").and_then(|a| a.get("untrusted")).and_then(Value::as_bool)) == Some(true) {
            let (k, v) = (format!("{}{service}/{env}", template_previews::TRUST), "1".to_string());
            self.db(move |s| s.set_state(&k, &v)).await?;
            let drop: std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> = Box::pin(self.drop_seeded(&svc.project, env));
            drop.await?;
            // The drop's delete swept this environment's keys with it (its own may have been one):
            // untrusted again before the row is made again, never a moment without it.
            let (k, v) = (format!("{}{service}/{env}", template_previews::TRUST), "1".to_string());
            self.db(move |s| s.set_state(&k, &v)).await?;
        }
        self.ensure_environment(&svc, env, branch.as_ref().map(|b| b.as_deref()), ephemeral, &pname).await?;
        // Kept by a person (`ephemeral: false`): no longer a template preview to delete.
        if ephemeral == Some(false) {
            let k = format!("{}{service}/{env}", template_previews::MADE);
            self.db(move |s| s.take_state(&k)).await?;
        }
        if let Some(vars) = copied.filter(|v| !v.is_empty()) {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.change_variables(&sid, &e, &vars, &[], &BTreeSet::new())).await?;
        }
        if let Some(on) = hold {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_hold(&sid, &e, on.then_some(crate::deploy::MANUAL_HOLD))).await?;
            self.changed(service);
        }
        if let Some(h) = hostname {
            self.set_hostname(service, env, &h).await?;
        }
        // Its own size and scale: each field replaces the service's, null goes back to it.
        if let Some(patch) = o.get("run") {
            let Value::Object(p) = patch else { return Err(Error::BadRequest("run is an object".into())) };
            if let Some(k) = p.keys().find(|k| !crate::model::ENV_RUN_FIELDS.contains(&k.as_str())) {
                return Err(Error::BadRequest(format!("run.{k} is the service's; an environment sets {}", crate::model::ENV_RUN_FIELDS.join(", "))));
            }
            let (sid, e) = (service.to_string(), env.to_string());
            let mut row = self.db(move |s| s.environment(&sid, &e)).await?;
            for (k, v) in p {
                if v.is_null() {
                    row.run.remove(k);
                } else {
                    row.run.insert(k.clone(), v.clone());
                }
            }
            svc.for_env(&row).map_err(|e| Error::BadRequest(e.to_string().replace("no longer fit", "don't fit")))?;
            let (sid, e, run) = (service.to_string(), env.to_string(), row.run);
            self.db(move |s| s.set_env_run(&sid, &e, &run)).await?;
            self.settings_changed();
        }
        match o.get("feedback") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(on)) => {
                let (sid, e) = (service.to_string(), env.to_string());
                let row = self.db(move |s| s.environment(&sid, &e)).await?;
                if *on && !row.ephemeral {
                    return Err(Error::BadRequest("feedback is for a preview environment (ephemeral)".into()));
                }
                let (sid, e, on) = (service.to_string(), env.to_string(), *on);
                self.db(move |s| s.set_feedback(&sid, &e, on)).await?;
            }
            Some(_) => return Err(Error::BadRequest("feedback is a boolean".into())),
        }
        if let Some(on) = paused {
            self.set_env_paused(service, env, on).await?;
            // A person's say holds over the schedule until its window ends ("held").
            let k = format!("sched-paused:{service}/{env}");
            let _ = self.db(move |s| s.set_state(&k, "held")).await;
            self.changed(service);
        }
        if let Some(m) = maintenance {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_maintenance(&sid, &e, m.as_deref())).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(patch) = pages_patch {
            let (sid, e) = (service.to_string(), env.to_string());
            let set: Vec<(String, Option<String>)> = patch.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string))).collect();
            self.db(move |s| s.patch_pages(&sid, &e, &set)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(rules) = allow_ips {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_allow_ips(&sid, &e, &rules)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(rules) = firewall {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_firewall(&sid, &e, &rules)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if attack_mode.is_some() || challenge_until.is_some() {
            let mut a = self.attack(service, env).await?;
            if let Some(m) = attack_mode {
                a.mode = m;
            }
            if let Some(u) = challenge_until {
                a.until = u;
            }
            self.set_attack(service, env, a).await?;
            self.changed(service);
        }
        // Instances are made from the next deploy on with it (a network of their own, the proxy's
        // variables); what runs keeps its way out until then, and `needs_deploy` says so.
        if let Some(eg) = egress {
            let (sid, e) = (service.to_string(), env.to_string());
            let who = by.clone();
            self.db(move |s| s.set_egress(&sid, &e, &eg, who.as_deref())).await?;
            self.settings_changed();
            self.changed(service);
        }
        if let Some(rules) = headers {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_headers(&sid, &e, &rules)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(p) = pause_schedule {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_pause_schedule(&sid, &e, p.as_ref())).await?;
            self.changed(service);
        }
        if let Some(c) = config {
            let (sid, e, c2) = (service.to_string(), env.to_string(), c);
            // Audited with the environment's change (`audit.environment`, `config` among what
            // changed); its instances see it at their next read.
            self.db(move |s| s.set_runtime_config(&sid, &e, c2.as_ref())).await?;
            self.changed(service);
        }
        if let Some(text) = redirects {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_redirects(&sid, &e, text.as_deref())).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(all) = snippets {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_snippets(&sid, &e, &all)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(m) = mirror {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_mirror(&sid, &e, m.as_ref())).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(f) = freeze {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_freeze(&sid, &e, f.as_ref())).await?;
            self.changed(service);
        }
        if let Some(sp) = split {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_split(&sid, &e, sp.as_ref())).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(routes) = routes {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_routes(&sid, &e, &routes)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(checks) = checks {
            let (sid, e, names) = (service.to_string(), env.to_string(), checks.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
            let kept = names.clone();
            let gone = self
                .db(move |s| {
                    let before = s.environment(&sid, &e)?.checks;
                    s.set_checks(&sid, &e, &checks)?;
                    Ok(before.into_iter().map(|c| c.name).filter(|n| !kept.contains(n)).collect::<Vec<_>>())
                })
                .await?;
            // A removed check's state goes with it: down or slow as it went, its alert resolves.
            let prefix = format!("{}/", crate::env_key(service, env));
            let removed = {
                let mut runs = self.check_states.lock();
                let removed = gone
                    .into_iter()
                    .flat_map(|n| {
                        let (down, slow) = runs.get(&format!("{prefix}{n}")).map_or((false, false), |r| (r.down_since.is_some(), r.slow));
                        [("check.down", "check", n.clone(), down), ("check.slow", "check", n, slow)]
                    })
                    .collect();
                runs.retain(|k, _| !k.strip_prefix(&prefix).is_some_and(|n| !names.iter().any(|x| x == n)));
                removed
            };
            self.resolve_removed(service, env, removed).await;
            self.changed(service);
        }
        if let Some(limit) = rate_limit {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_rate_limit(&sid, &e, limit.as_ref())).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        // The label it answers to under the project's preview domain (roll previews sets it).
        if let Some(label) = preview_label {
            let (sid, e, p) = (service.to_string(), env.to_string(), svc.project.clone());
            self.db(move |s| s.set_preview_host(&sid, &e, &p, label.as_deref())).await?;
            self.hosts_changed();
        }
        // Its deploys' reports to the Git host, from the next one on.
        if let Some(Value::Bool(on)) = o.get("report") {
            let (sid, e, on) = (service.to_string(), env.to_string(), *on);
            self.db(move |s| s.set_report(&sid, &e, on)).await?;
            self.changed(service);
        }
        // Its badge answers anyone from now on (or no one).
        if let Some(Value::Bool(on)) = o.get("badge") {
            let (sid, e, on) = (service.to_string(), env.to_string(), *on);
            self.db(move |s| s.set_badge(&sid, &e, on)).await?;
            self.changed(service);
        }
        // From the next deploy on: what's put live waits for them.
        if let Some(n) = approvals {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_approvals(&sid, &e, n)).await?;
            self.changed(service);
        }
        // On its answers from the next request on.
        if let Some(h) = hsts {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_hsts(&sid, &e, h.as_ref().map(Option::as_ref))).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        // Kept from the next pruning pass on.
        if let Some(days) = keep_days {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_keep_days(&sid, &e, days)).await?;
            self.changed(service);
        }
        // Kept from the next hourly pass on (logs::expire_pass).
        if let Some(days) = retention {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_log_retention(&sid, &e, days)).await?;
            self.changed(service);
        }
        // Web Vitals: the proxy tags its pages from the next request on.
        if let Some(Value::Bool(on)) = o.get("vitals") {
            let (sid, e, on) = (service.to_string(), env.to_string(), *on);
            self.db(move |s| s.set_vitals(&sid, &e, on)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        // CSP reports: its answers name roll's endpoint from the next request on.
        if let Some(Value::Bool(on)) = o.get("csp_reports") {
            let (sid, e, on) = (service.to_string(), env.to_string(), *on);
            self.db(move |s| s.set_csp_reports(&sid, &e, on)).await?;
            self.live(service, env).forget_gate();
            self.changed(service);
        }
        if let Some(Value::Bool(on)) = o.get("redeploy_on_secrets") {
            let (sid, e, on) = (service.to_string(), env.to_string(), *on);
            self.db(move |s| s.set_redeploy_on_secrets(&sid, &e, on)).await?;
            // Watched from now on (a watch already running ends itself once it's off).
            if on {
                self.watch_secrets_of(service).await;
            }
        }
        // Traces: a token of the environment's own (kept sealed: it goes into every deploy's
        // variables), or none. Its variables reach instances at the next deploy.
        match o.get("traces") {
            Some(Value::Bool(true)) => {
                let (sid, e) = (service.to_string(), env.to_string());
                self.db(move |s| s.ensure_trace_token(&sid, &e)).await?;
                self.live(service, env).forget_gate();
                self.changed(service);
            }
            Some(Value::Bool(false)) => {
                let (sid, e) = (service.to_string(), env.to_string());
                self.db(move |s| s.delete_trace_token(&sid, &e)).await?;
                self.live(service, env).forget_gate();
                self.changed(service);
            }
            _ => {}
        }
        // The Git tags it deploys, read and checked above.
        if let Some(set) = deploy_tags {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_deploy_tags(&sid, &e, set.as_ref().map(|(p, seen)| (p.as_str(), seen.as_slice())))).await?;
        }
        match o.get("follow_tag") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(on)) => {
                if *on && !matches!(&svc.source, Source::Image { image } if !image.contains('@')) {
                    return Err(Error::BadRequest("follow_tag is for an image service whose image has a tag (not a digest)".into()));
                }
                let (sid, e, on) = (service.to_string(), env.to_string(), *on);
                self.db(move |s| s.set_follow_tag(&sid, &e, on)).await?;
            }
            Some(_) => return Err(Error::BadRequest("follow_tag is a boolean".into())),
        }
        match o.get("wait_for_ci") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(on)) => {
                let (sid, e, on) = (service.to_string(), env.to_string(), *on);
                self.db(move |s| s.set_wait_for_ci(&sid, &e, on)).await?;
            }
            Some(_) => return Err(Error::BadRequest("wait_for_ci is a boolean".into())),
        }
        if let Some(access) = access {
            let (sid, e, a) = (service.to_string(), env.to_string(), access.clone());
            self.db(move |s| s.set_access(&sid, &e, a.as_ref())).await?;
            self.set_access_cache(service, env, Some(access));
        }
        // A preview's trust, kept apart from its access (`access: null`, a public preview, never
        // clears it), and its access's own flag agreeing.
        let trust = untrusted.or_else(|| o.get("access").and_then(|a| a.get("untrusted")).and_then(Value::as_bool));
        if let Some(u) = trust {
            let (sid, e, k) = (service.to_string(), env.to_string(), format!("{}{service}/{env}", template_previews::TRUST));
            let changed = self
                .db(move |s| {
                    s.set_state(&k, if u { "1" } else { "0" })?;
                    match s.access(&sid, &e)? {
                        Some(mut a) if a.untrusted != u => {
                            a.untrusted = u;
                            s.set_access(&sid, &e, Some(&a))?;
                            Ok(true)
                        }
                        _ => Ok(false),
                    }
                })
                .await?;
            if changed {
                self.set_access_cache(service, env, None);
            }
        }
        if let Some(paths) = preflight {
            let (sid, e) = (service.to_string(), env.to_string());
            if !self.db(move |s| s.set_preflight(&sid, &e, &paths)).await? {
                return Err(Error::Conflict("preflight is for an environment with a gate (access): it has none".into()));
            }
            self.set_access_cache(service, env, None);
        }
        let mut new_urls = Vec::new();
        if let Some((beats, tokens)) = heartbeats {
            let (sid, e) = (service.to_string(), env.to_string());
            let fresh: Vec<String> = tokens.iter().map(|(n, _)| n.clone()).collect();
            let (slug, gone) = self
                .db(move |s| {
                    let before = s.environment(&sid, &e)?.heartbeats;
                    s.set_heartbeats(&sid, &e, &beats)?;
                    // A new one (a name used before, an environment made again) starts with no ping.
                    for name in &fresh {
                        crate::heartbeats::forget(s, &sid, &e, name)?;
                    }
                    // A removed one's missed mark goes with it: missed as it went, its alert resolves.
                    let gone = before.into_iter().map(|b| b.name).filter(|n| !beats.iter().any(|b| &b.name == n));
                    let gone = gone.map(|n| crate::heartbeats::take_missed(s, &sid, &e, &n).map(|missed| (n, missed))).collect::<Result<Vec<(String, bool)>>>()?;
                    Ok((s.environment(&sid, &e)?.slug, gone))
                })
                .await?;
            self.resolve_removed(service, env, gone.into_iter().map(|(n, missed)| ("heartbeat.missed", "heartbeat", n, missed)).collect()).await;
            // Where each new heartbeat pings: shown this once (only its token's hash is kept).
            new_urls = tokens.into_iter().map(|(name, token)| (name, format!("{}{}{token}", self.url(&slug), crate::heartbeats::PATH))).collect();
            self.changed(service);
        }
        // Its schedules (a cron's, run.schedules) off or on; deploys and runs go on either way.
        match o.get("scheduled") {
            None => {}
            Some(Value::Bool(on)) => {
                let (sid, e, on) = (service.to_string(), env.to_string(), *on);
                self.db(move |s| s.set_scheduled(&sid, &e, on)).await?;
            }
            Some(_) => return Err(Error::BadRequest("scheduled is a boolean".into())),
        }
        if let Some(on) = data {
            let (sid, e) = (service.to_string(), env.to_string());
            let ephemeral = self.db(move |s| s.environment(&sid, &e)).await?.ephemeral;
            if on && ephemeral {
                return Err(Error::BadRequest("data: a preview's is roll previews' to branch".into()));
            }
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_env_data(&sid, &e, on)).await?;
            match on {
                true => {
                    let sid = service.to_string();
                    let svc = self.db(move |s| s.service(&sid)).await?;
                    let log = self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System);
                    for line in self.ensure_branches(&svc, env).await.map_err(|e| Error::BadRequest(format!("data: {e:#}")))? {
                        log.line(line);
                    }
                }
                false => self.drop_branches(service, env, None).await,
            }
            self.settings_changed();
        } else if !existed {
            self.own_data_by_default(service, env).await?;
        }
        // A preview's databases: each template it links gets an environment of its name.
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await?;
        let log = self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System);
        for line in self.template_previews(&svc, &row).await {
            log.line(line);
        }
        let mut view = self.environment(service, env).await?;
        view.heartbeat_urls.extend(new_urls);
        Ok(view)
    }

    /// A new environment's data, when its `PUT` didn't say (Railway's, Render's and Supabase's
    /// default): its own, unless it's production (the databases themselves), a preview (roll
    /// previews' to branch: ephemeral, or a `pv-` one) or its service links only data that can't
    /// be branched (a tasks tenant: it keeps sharing, its answer's `cannot_branch` says so). Its
    /// branches are made in the background (review 37, nit 2: a mask can take minutes), and the
    /// environment stays protected for members until each is recorded; a deploy waits for them
    /// (`ensure_branches` waits on the claim). A link made later gets its branch at the next
    /// deploy. A branch that can't be made now never fails the create: that database is left out
    /// until a deploy makes one, said in its log, never production's.
    async fn own_data_by_default(self: &Arc<Self>, service: &str, env: &str) -> Result<()> {
        if env == PRODUCTION || env.starts_with("pv-") {
            return Ok(());
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row, links) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?, s.links(&sid)?))).await?;
        let data: Vec<LinkKind> = links.into_iter().map(|(k, _, _)| k).filter(|k| *k != LinkKind::Service).collect();
        if row.ephemeral || (!data.is_empty() && !data.iter().any(|k| k.branches())) {
            return Ok(());
        }
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| s.set_env_data(&sid, &e, true)).await?;
        self.settings_changed();
        let (this, env) = (self.clone(), env.to_string());
        tokio::spawn(async move {
            let log = this.logs.sink(format!("env:{}/{env}", svc.id), crate::logs::Stream::System);
            match this.ensure_branches(&svc, &env).await {
                Ok(left_out) => left_out.into_iter().for_each(|l| log.line(l)),
                Err(err) => {
                    tracing::warn!(service = %svc.id, env, error = %format!("{err:#}"), "apps: a new environment's own data isn't all made yet");
                    log.line(format!("its own data: {err:#}; that database is left out (never production's) until a deploy makes its branch"));
                }
            }
            this.settings_changed();
        });
        Ok(())
    }

    /// Before a deploy: each resource the environment reads as it is (not a preview's, not a
    /// branch of its own) gets ready for it ([`integrations::Resources::before_deploy`]). What
    /// couldn't be is returned, a line each for the deploy's log; the deploy goes on.
    pub(crate) async fn ready_links(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) -> Vec<String> {
        if env.ephemeral {
            return Vec::new();
        }
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let Ok((links, own_data)) = self.db(move |s| Ok((s.links_minted(&sid)?, s.env_data(&sid, &e)?))).await else { return Vec::new() };
        let mut said = Vec::new();
        for (kind, r, _, _) in links.into_iter().filter(|(k, ..)| *k != LinkKind::Service && !(own_data && k.branches())) {
            if let Err(e) = self.deps.resources.before_deploy(kind, &r).await {
                tracing::warn!(service = %svc.id, kind = kind.as_str(), r#ref = %r, error = %e, "apps: a link's resource wasn't made ready for the deploy");
                said.push(format!("{} {r}: {e:#}", kind.as_str()));
            }
        }
        said
    }

    /// An environment with data of its own: a branch of each database it links that has none
    /// yet (a link made since, or the first time), made by the resource's product. One per
    /// project, environment and resource (review 37, finding 3): claimed before it's made, so a
    /// request that finds another making it waits for that one and shares it. A resource the
    /// project's previews leave out is left out of the environment (recorded, asked again at the
    /// next deploy), never a failure: what's returned is a line each for the log.
    pub(crate) async fn ensure_branches(self: &Arc<Self>, svc: &ServiceRow, env: &str) -> anyhow::Result<Vec<String>> {
        let (sid, e) = (svc.id.clone(), env.to_string());
        let (on, links, have) = self.db(move |s| Ok((s.env_data(&sid, &e)?, s.links_minted(&sid)?, s.env_branches(&sid, &e)?))).await?;
        let mut left_out = Vec::new();
        if !on {
            return Ok(left_out);
        }
        // Every link is tried (each failure recorded for the environment's answer); the first
        // failure is the answer.
        let mut failed = None;
        for (kind, r, _, _) in links.into_iter().filter(|(k, ..)| k.branches()) {
            if have.iter().any(|(k, rr, _)| *k == kind && *rr == r) {
                continue;
            }
            match self.ensure_branch(svc, env, kind, &r).await {
                Ok(Some(why)) => left_out.push(format!("{} {r} is left out of {env}: {why}", kind.as_str())),
                Ok(None) => {}
                Err(e) => {
                    failed.get_or_insert(e.context(format!("{} {r}", kind.as_str())));
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(left_out),
        }
    }

    /// [`Self::ensure_branches`] for one link: made, shared or waited for. `Some(why)`: the
    /// project's previews leave it out.
    async fn ensure_branch(self: &Arc<Self>, svc: &ServiceRow, env: &str, kind: LinkKind, r: &str) -> anyhow::Result<Option<String>> {
        /// How long a request waits for another's branch (each mask has a 600 s budget).
        const WAIT: Duration = Duration::from_secs(30 * 60);
        let started = tokio::time::Instant::now();
        loop {
            // A name nobody can guess: names may be global (Redis'), and one someone made first
            // would be refused, never adopted.
            let name = format!("roll-apps-{}", crate::model::random(12));
            let (sid, p, e, rr, n) = (svc.id.clone(), svc.project.clone(), env.to_string(), r.to_string(), name.clone());
            match self.db(move |s| s.claim_env_branch(&sid, &p, &e, kind, &rr, &n, s.now()?)).await? {
                store::BranchClaim::Have => return Ok(None),
                store::BranchClaim::Waiting if started.elapsed() < WAIT => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
                store::BranchClaim::Waiting => anyhow::bail!("{} {r}'s branch for {env} is still being made by another request", kind.as_str()),
                store::BranchClaim::Mine => {}
            }
            // Kept fresh while it's made: a claim left stale is a stopped maker's.
            let beat = async {
                loop {
                    tokio::time::sleep(store::BRANCH_CLAIM_BEAT).await;
                    let (p, e, rr, n) = (svc.project.clone(), env.to_string(), r.to_string(), name.clone());
                    let _ = self.db(move |s| s.touch_branch_claim(&p, &e, kind, &rr, &n, s.now()?)).await;
                }
            };
            let made = tokio::select! {
                made = self.deps.resources.branch(&svc.project, kind, r, &name) => made,
                _ = beat => unreachable!("it beats until the branch is made"),
            };
            // No copy, and why (said in the environment's answer until one is made).
            let release = |why: String, failed: bool| {
                let (sid, p, e, rr, n) = (svc.id.clone(), svc.project.clone(), env.to_string(), r.to_string(), name.clone());
                self.db(move |s| s.release_branch_claim(&sid, &p, &e, kind, &rr, &n, &why, failed))
            };
            let minted = match made {
                Ok(Some(integrations::Branch::Made(m))) => m,
                Ok(Some(integrations::Branch::LeftOut(why))) => {
                    release(why.clone(), false).await?;
                    return Ok(Some(why));
                }
                Ok(None) => {
                    let err = anyhow::anyhow!("{} {r} can't be branched on this node", kind.as_str());
                    release(format!("{err:#}"), true).await?;
                    return Err(err);
                }
                // In roll previews' words (a mask failing or refusing, such as a schema past its
                // column cap): never a credential (`masked_branch` masks its errors).
                Err(err) => {
                    release(format!("{err:#}"), true).await?;
                    return Err(err);
                }
            };
            let (sid, p, e, rr, n) = (svc.id.clone(), svc.project.clone(), env.to_string(), r.to_string(), name.clone());
            if self.db(move |s| s.put_env_branch(&sid, &p, &e, kind, &rr, &n, &minted, s.now()?)).await? {
                return Ok(None);
            }
            // Its claim was taken over (this one looked stopped): this branch is an orphan, the
            // other's is the environment's.
            tracing::warn!(service = %svc.id, env, kind = kind.as_str(), r#ref = r, "apps: a branch made under a claim taken over is deleted; the environment shares the other");
        }
    }

    /// The environment's branches taken off it (one link's with `only`), each deleted once no
    /// other environment uses it.
    pub(crate) async fn drop_branches(self: &Arc<Self>, service: &str, env: &str, only: Option<(LinkKind, String)>) {
        let (sid, e) = (service.to_string(), env.to_string());
        let taken = match self.db(move |s| s.take_env_branches(&sid, &e, only.as_ref().map(|(k, r)| (*k, r.as_str())))).await {
            Ok(t) => t,
            Err(e) => return tracing::warn!(service, env, error = %e, "apps: an environment's branches couldn't be read"),
        };
        for (kind, r, kept, used) in taken.into_iter().filter(|(.., used)| !used) {
            let _ = used;
            if let Err(e) = self.deps.resources.unbranch(kind, &r, &kept).await {
                tracing::warn!(service, env, kind = kind.as_str(), r#ref = %r, error = %e, "apps: a branch couldn't be deleted: tried again each minute");
                let rr = r.clone();
                let _ = self.db(move |s| s.add_orphan_branch(kind, &rr, &kept)).await;
            }
        }
    }

    /// Branches whose delete failed (the product away, a fleet's owner moving), tried again:
    /// each one deleted is forgotten, the rest wait for the next minute.
    pub(crate) async fn retry_orphan_branches(self: &Arc<Self>) {
        // A claim whose maker stopped (a crash between a branch made and recorded): its branch,
        // by name, among them.
        if let Err(e) = self.db(|s| s.sweep_branch_claims(s.now()?)).await {
            tracing::warn!(error = %e, "apps: stale branch claims couldn't be swept");
        }
        let Ok(orphans) = self.db(|s| s.orphan_branches(50)).await else { return };
        for (kind, r, kept) in orphans {
            if self.deps.resources.unbranch(kind, &r, &kept).await.is_ok() {
                let rr = r.clone();
                let _ = self.db(move |s| s.forget_orphan_branch(kind, &rr, &kept)).await;
            }
        }
    }

    /// Tear an environment down: instances, volume, domains, variables; deployments stay in
    /// history as `removed`.
    /// `audit`: its entry, written with the environment row's delete (never with the cleanup
    /// before it: a delete that loses a race, or fails before the row goes, has none).
    pub async fn delete_environment(self: &Arc<Self>, service: &str, env: &str, audit: Option<Audit>) -> Result<()> {
        let (sid, e) = (service.to_string(), env.to_string());
        let (row, throwaway) = self.db(move |s| {
            let row = s.environment(&sid, &e)?;
            let throwaway = template_previews::never_backed_up(s, &s.service(&sid)?, &row)?;
            Ok((row, throwaway))
        })
        .await?;
        self.refuse_followed(service, Some(env)).await?;
        // A preview's `run.teardown` first, while its deployment and variables are still there.
        if row.ephemeral {
            self.teardown_command(service, env).await;
        }
        // Its jobs' ids, for their logs: the rows go with the environment.
        let (sid, e) = (service.to_string(), env.to_string());
        let jobs = self.db(move |s| s.jobs_started(&sid, &e, 0, i64::MAX)).await.unwrap_or_default();
        for d in self.store.pending_deployments(service)?.into_iter().filter(|d| d.environment == env) {
            self.cancel(service, env, &d.id).await.ok();
        }
        // The row goes first: from here no request finds the environment, so nothing makes its
        // live state (or a container, or the volume) again behind the teardown.
        let (sid, e) = (service.to_string(), env.to_string());
        let domains = self.db(move |s| s.custom_domains_of(&sid, Some(&e))).await?;
        // Its branches first (deleted once no other environment uses them): the rows naming them
        // would go with it.
        self.drop_branches(service, env, None).await;
        self.drop_sandboxes(service, Some(env)).await;
        let (sid, e) = (service.to_string(), env.to_string());
        if let Ok(gone) = self.db(move |s| s.drop_next_cache(&sid, Some(&e), true)).await {
            self.drop_cache_objects(gone);
        }
        self.drop_check_failures(service, Some(env)).await;
        // Its views' networks go after their instances (the rows go with it).
        let (sid, e) = (service.to_string(), env.to_string());
        let views = self.db(move |s| s.view_deployments(&sid, Some(&e))).await?;
        let (sid, e) = (service.to_string(), env.to_string());
        self.audited(audit, move |s| s.delete_environment(&sid, &e)).await?;
        // Its seed's record: a seed still running finds it gone and writes nothing back.
        let key = crate::preview_seed::seed_key(service, env, row.created_at);
        let _ = self.db(move |s| s.take_state(&key)).await;
        // Its peer after the row (a check in flight finishes first; none starts again).
        self.drop_peer(service, env).await;
        self.hosts_changed();
        // Its interception's state here goes with it (the network's, and the CA itself, with the
        // project environment's last closed service: `drop_network_if_unused`).
        let key = env_key(service, env);
        self.intercept_renewing.lock().remove(&key);
        self.intercept_stale.lock().remove(&key);
        self.release_domains(&domains).await;
        self.teardown_live(service, env).await;
        self.set_access_cache(service, env, None);
        // And whatever its live state didn't know (an earlier process's instances, a sandbox or
        // waker, a run): left on its network, the network and its relays would stay.
        for name in self.deps.runtime.list_env(service, env).await {
            self.deps.runtime.remove(&name).await;
        }
        self.drop_view_networks(&views).await;
        // Its last backup before the volume goes (kept a week), its instances stopped first; a
        // preview's goes with it, never backed up.
        let sid = service.to_string();
        let had = self.db(move |s| s.service(&sid)).await.is_ok_and(|s| s.run.volume.is_some());
        self.last_backup(service, env, had && !throwaway).await;
        // And whatever backups it has go with it: a seeded preview's would be another
        // environment's data under its name.
        if throwaway {
            self.drop_backups(service, env).await;
        }
        // One that stays (something still mounts it) is removed when an environment of its name is
        // made again, which is refused until it's gone (`ensure_environment_as`).
        if let Err(err) = self.deps.runtime.remove_volume(&volume_name(service, env)).await {
            tracing::warn!(service, env, error = %format!("{err:#}"), "apps: a deleted environment's volume stays");
        }
        let sid = service.to_string();
        if let Ok(svc) = self.db(move |s| s.service(&sid)).await {
            self.drop_network_if_unused(&svc.project, env, service).await;
        }
        // Its logs go with it (a deleted environment's are never read again), its jobs' too.
        for key in crate::logs::env_keys(service, env).into_iter().chain(jobs.iter().map(|j| format!("job:{j}"))) {
            self.logs.delete(&key).await;
        }
        self.delete_profiles(service, env).await;
        Ok(())
    }

    /// The project environment's network, once `leaving` was its last service there.
    async fn drop_network_if_unused(self: &Arc<Self>, project: &str, env: &str, leaving: &str) {
        let (p, e, l) = (project.to_string(), env.to_string(), leaving.to_string());
        if let Ok(false) = self.db(move |s| s.env_in_use(&p, &e, &l)).await {
            self.deps.runtime.remove_network(&network_name(project, env)).await;
            self.deps.runtime.remove_network(&closed_network_name(project, env)).await;
            self.intercept_cas.lock().remove(&closed_network_name(project, env));
            self.intercept_pending.lock().remove(&closed_network_name(project, env));
            // Its build caches too: no service of the project builds there any more; and its
            // placeholders and interception end.
            let (p, e) = (project.to_string(), env.to_string());
            if let Ok(gone) = self.db(move |s| s.drop_build_caches(&p, &e)).await {
                self.drop_cache_objects(gone);
            }
            if let Err(e) = self.deps.secrets.end_intercept(project, env).await {
                tracing::warn!(project, env, error = %e, "apps: a closed environment's placeholders couldn't be ended");
            }
        }
    }

    /// A private environment's gate (none: public), cached on its owner.
    pub async fn access(self: &Arc<Self>, service: &str, env: &str) -> Result<Option<Access>> {
        if let Some(a) = self.access.lock().get(&env_key(service, env)) {
            return Ok(a.clone());
        }
        let seen = self.access_gen.load(std::sync::atomic::Ordering::SeqCst);
        let (sid, e) = (service.to_string(), env.to_string());
        let a = self.db(move |s| s.access(&sid, &e)).await?;
        let mut cache = self.access.lock();
        if self.access_gen.load(std::sync::atomic::Ordering::SeqCst) == seen {
            cache.insert(env_key(service, env), a.clone());
        }
        Ok(a)
    }

    /// Change the access cache after the store has the change: `Some` caches it, `None` forgets.
    pub(crate) fn set_access_cache(&self, service: &str, env: &str, access: Option<Option<Access>>) {
        let mut cache = self.access.lock();
        self.access_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match access {
            Some(a) => cache.insert(env_key(service, env), a),
            None => cache.remove(&env_key(service, env)),
        };
    }

    async fn teardown_live(&self, service: &str, env: &str) {
        self.cancel_jobs(service, env);
        self.responses.clear(&env_key(service, env));
        let live = self.lives.lock().remove(&env_key(service, env));
        if let Some(l) = live {
            l.shutdown().await;
        }
    }

    /// The live state of an environment on this node (made on first use).
    pub fn live(self: &Arc<Self>, service: &str, env: &str) -> Arc<EnvLive> {
        self.lives
            .lock()
            .entry(env_key(service, env))
            .or_insert_with(|| {
                let l = EnvLive::new(service, env, self.deps.runtime.clone(), self.cfg.live.clone(), self.logs.sink(format!("env:{service}/{env}"), Stream::System));
                l.set_capped(self.capped.lock().contains(service));
                l
            })
            .clone()
    }

    pub fn lives(&self) -> Vec<Arc<EnvLive>> {
        self.lives.lock().values().cloned().collect()
    }

    pub async fn sleep(self: &Arc<Self>, service: &str, env: &str) -> Result<Environment> {
        self.environment(service, env).await?;
        let live = self.live(service, env);
        live.may_sleep().map_err(Error::Conflict)?;
        live.sleep().await;
        // A preview's databases sleep with it.
        let (sid, e) = (service.to_string(), env.to_string());
        if let Ok((svc, row)) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await
            && row.ephemeral
        {
            self.sleep_template_previews(&svc, env).await;
        }
        self.environment(service, env).await
    }

    pub async fn wake(self: &Arc<Self>, service: &str, env: &str) -> Result<Environment> {
        self.environment(service, env).await?;
        self.refuse_template_env_off(service, env).await?;
        self.load_live(service, env).await?;
        let live = self.live(service, env);
        live.acquire().await.map_err(|e| Error::wake(&e, e.to_string()))?;
        self.environment(service, env).await
    }

    /// `POST …/instances/{name}/restart`: just that one, replaced ([`EnvLive::restart_instance`]).
    pub async fn restart_instance(self: &Arc<Self>, service: &str, env: &str, name: &str) -> Result<Environment> {
        self.environment(service, env).await?;
        self.refuse_template_env_off(service, env).await?;
        let live = self.load_live(service, env).await?;
        live.may_start().map_err(Error::Conflict)?;
        live.restart_instance(name).await.map_err(|e| if e.starts_with("no instance") { Error::NotFound(e) } else { Error::Conflict(e) })?;
        self.environment(service, env).await
    }

    pub async fn restart(self: &Arc<Self>, service: &str, env: &str) -> Result<Environment> {
        self.environment(service, env).await?;
        self.refuse_template_env_off(service, env).await?;
        // Never stopped where nothing could start again.
        self.load_live(service, env).await?.may_start().map_err(Error::Conflict)?;
        self.live(service, env).restart().await;
        self.environment(service, env).await
    }

    /// Make sure this node's live state knows the environment's active deployment (after a
    /// restart or a takeover). Someone is here: with nothing running, what couldn't be read is
    /// read again before anything starts, not at the next minute's pass.
    pub async fn load_live(self: &Arc<Self>, service: &str, env: &str) -> Result<Arc<EnvLive>> {
        let live = self.load_kept(service, env).await?;
        if live.template().is_some_and(|t| t.unread.is_some() && t.site.is_none()) && live.awake() == 0 && !live.paused() {
            self.read_before_start(&live).await;
        }
        Ok(live)
    }

    /// [`Self::load_live`] with nobody waiting for it (a service's new owner).
    pub(crate) async fn load_kept(self: &Arc<Self>, service: &str, env: &str) -> Result<Arc<EnvLive>> {
        let known = self.lives.lock().get(&env_key(service, env)).cloned();
        if let Some(live) = known.filter(|l| l.template().is_some()) {
            return Ok(live);
        }
        // Refused, what's live is loaded and served all the same: only deploys stop on it (the
        // worker). A cluster table made anew by nodes of an older version counts epochs from 1 again, and the fences stay.
        if let Err(e) = self.fence(service).await
            && self.owns(service)
        {
            tracing::warn!(service, env, error = %e, "apps: a service's fence couldn't be raised; it's loaded as it is, and nothing deploys until it can be");
        }
        // Only an environment that exists gets live state.
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        // Only the service's owner has live state: a request that reached this node as the
        // service moved away mustn't take what the next owner kept (a runtime the nodes share),
        // nor start instances here that nothing will stop (one this node alone runs).
        let Some(stay) = self.stay(service) else {
            return Err(Error::Unavailable("the service is moving to another node; try again in a moment".into()));
        };
        let live = self.live(service, env);
        // Paused before anything starts: an owner taking over keeps it paused.
        live.set_paused(row.paused);
        if row.active.is_none() {
            return Ok(live);
        }
        // One load for everyone who comes meanwhile, on a task of its own: whoever leaves doesn't
        // end it. (They wait right here, so nothing is left behind of one who leaves then.)
        let one = live.loading.clone().lock_owned().await;
        if live.template().is_some() {
            return Ok(live);
        }
        let (this, l) = (self.clone(), live.clone());
        let load = tokio::spawn(async move {
            let _one = one;
            this.load_from(&l, stay).await
        });
        load.await.map_err(|e| Error::Internal(e.to_string()))??;
        Ok(live)
    }

    /// The environment's live deployment into `live`, for the service's `stay` here. A product that
    /// doesn't answer counts as one that can't be read after `load_within`: what runs is kept with
    /// the values it has, and nothing starts before they're read ([`live::Unread`]). Its caller
    /// holds [`EnvLive::loading`], and may have waited for it: nothing from before that counts.
    async fn load_from(self: &Arc<Self>, live: &Arc<EnvLive>, stay: u64) -> Result<()> {
        let (service, env) = (live.service.as_str(), live.env.as_str());
        // (One that left and came back has another live state.)
        let here = || match self.still_here(service, Some(stay)) {
            true => Ok(()),
            false => Err(Error::Unavailable("the service is moving to another node; try again in a moment".into())),
        };
        here()?;
        if live.template().is_some() {
            return Ok(());
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        live.set_paused(row.paused);
        let Some(active) = row.active.clone() else { return Ok(()) };
        let dep = self.db(move |s| s.deployment(&active)).await?;
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        // No CA kept for it here (a restart, a takeover): its interception CA's key lived only in
        // the node that made it, so the instances this adopts trust one no proxy can serve.
        let unknown_ca = row.egress.closed() && !self.intercept_cas.lock().contains_key(&closed_network_name(&svc.project, env));
        let mut tpl = self.template_kept(&svc, &row, &dep, Some(self.cfg.live.load_within)).await?;
        here()?;
        if let Some(u) = &mut tpl.unread {
            u.once = true;
        }
        let unread = tpl.unread.clone();
        // Only where there is one. (Which keys it has isn't known while they can't be read.)
        let unknown_ca = unknown_ca && (deploy::has_ca(&tpl) || unread.is_some());
        if !live.adopt(Arc::new(tpl)).await {
            // A deploy went live meanwhile.
            return Ok(());
        }
        if let Some(u) = &unread {
            let log = self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System);
            log.line(u.said());
            if live.unkept() {
                log.line(live::unkept_said(false));
            }
            // Whatever starts without anyone here (a worker, an instance always on) waits for the
            // second reading too.
            let (this, l) = (self.clone(), live.clone());
            tokio::spawn(async move { this.read_before_start(&l).await });
        }
        // So they're moved to the CA its proxy serves now (the same image, a new deployment);
        // marked, so the minute's check moves them again if this doesn't go live. Not while its
        // variables can't be read: that deploy would stop on them, and the check moves them once
        // they can.
        if unknown_ca && live.awake() > 0 {
            self.intercept_stale.lock().insert(env_key(service, env));
        }
        if unknown_ca && live.awake() > 0 && unread.is_none() {
            let (this, sid, en, active) = (self.clone(), service.to_string(), env.to_string(), row.active.clone().unwrap_or_default());
            tokio::spawn(async move {
                let log = this.logs.sink(format!("env:{sid}/{en}"), crate::logs::Stream::System);
                match this.rollback(&sid, &en, &active, Some(model::ROLL.into()), true, false, None).await {
                    Ok(d) => log.line(format!("taken over with instances that trust an interception CA this node never had: moving them ({}) to the one its proxy serves", d.id)),
                    Err(e) => log.line(format!("taken over with instances that trust an interception CA this node never had, and moving them didn't start: {e}")),
                }
            });
        }
        Ok(())
    }

    /// [`Self::read_again`] before anything starts: right after roll restarted, a product is
    /// often only a moment behind it, and an app that starts then would go without its database.
    /// One reading for everyone who waits, and nobody waits long for it: a product that doesn't
    /// answer holds up no visitor.
    async fn read_before_start(self: &Arc<Self>, live: &Arc<EnvLive>) {
        let read = async {
            // Being read already: waited for right here, so a visitor who leaves leaves nothing
            // behind (how many come is up to them).
            let Ok(one) = live.reading.clone().try_lock_owned() else {
                drop(live.reading.lock().await);
                return;
            };
            let (this, l) = (self.clone(), live.clone());
            // On its own task: whoever leaves meanwhile doesn't end it.
            let _ = tokio::spawn(async move {
                let _one = one;
                if l.template().is_some_and(|t| t.unread.is_some()) && l.read_soon().await {
                    this.read_again(&l).await;
                }
            })
            .await;
        };
        // Still not answered: what may start without it does, and the reading goes on behind it.
        if tokio::time::timeout(Duration::from_secs(5), read).await.is_err() {
            live.read_twice();
        }
    }

    /// The live deployment's variables read again, for one loaded while they couldn't be
    /// ([`live::Unread`]). Read as a deploy's check reads them first, which makes nothing (a
    /// closed environment's placeholders live for two days): only what changed is made anew.
    /// Its caller holds [`EnvLive::reading`], so neither reading takes longer than
    /// `read_within`: past it, it's as if nothing had answered.
    pub(crate) async fn read_again(self: &Arc<Self>, live: &Arc<EnvLive>) {
        let Some((was, deployment)) = live.template().and_then(|t| Some((t.unread.clone()?, t.deployment.clone()))) else { return };
        let (sid, e, d) = (live.service.clone(), live.env.clone(), deployment.clone());
        let Ok((svc, row, dep)) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?, s.deployment(&d)?))).await else { return };
        if row.active.as_deref() != Some(deployment.as_str()) || !self.owns(&svc.id) {
            return;
        }
        let within = self.cfg.live.read_within;
        let read = async {
            match self.maker_deploys(&svc, &row, &dep).await {
                Ok(()) => self.checked_vars(&svc, &row, &dep.id).await.map(|r| r.unread()),
                // Held: its template says so.
                Err(Error::Conflict(_)) => Ok(None),
                Err(e) => Err(e),
            }
        };
        let now = match tokio::time::timeout(within, read).await {
            Ok(Ok(unread)) => unread,
            Ok(Err(e)) => Some(live::Unread { why: e.to_string(), starts: false, once: false }),
            Err(_) => Some(was.clone()),
        };
        if now.is_some_and(|n| n.same(&was)) {
            live.read_twice();
            return;
        }
        let Ok(Ok(tpl)) = tokio::time::timeout(within, self.template_kept(&svc, &row, &dep, None)).await else { return };
        let (now, held) = (tpl.unread.clone(), tpl.held);
        if !live.renew(Arc::new(tpl)).await || now.as_ref().is_some_and(|n| n.same(&was)) {
            return;
        }
        let log = self.logs.sink(format!("env:{}/{}", svc.id, row.name), crate::logs::Stream::System);
        // Held for its maker, none of them was read: [`Self::maker_deploys`] said why.
        if held {
            if live.unkept() {
                log.line(live::unkept_said(true));
            }
            return;
        }
        let Some(u) = now else {
            log.line("all of its variables can be read again");
            // What started without some of them meanwhile is replaced by what has them.
            for name in live.short_of_variables() {
                if let Err(e) = live.restart_instance(&name).await {
                    log.line(format!("{name} runs without some of its variables, and replacing it didn't work ({e}): restart it"));
                }
            }
            return;
        };
        log.line(u.said());
    }

    // ── variables ──

    /// An instance's variables, `roll://` references read (a deploy).
    pub async fn resolve_vars(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, deployment: &str) -> Result<ResolvedVars> {
        self.resolve_vars_as(svc, env, deployment, true, true).await
    }

    /// A deploy's variables for its hash and its checks (`roll://` read, a closed environment's
    /// placeholders not made: the instances' are, once, with their template).
    pub async fn checked_vars(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, deployment: &str) -> Result<ResolvedVars> {
        self.resolve_vars_as(svc, env, deployment, true, false).await
    }

    /// Whether a deploy of what's live in each of `envs` would go live with its variables as they
    /// are, asked before `link`'s credential is made anew for them: else the new one is made and
    /// every deploy with it stops ([`ResolvedVars::check_refs`]). What `link` itself doesn't give
    /// is left to the rotation, which may be what repairs it.
    pub(crate) async fn would_deploy(self: &Arc<Self>, service: &str, envs: &[String], link: (LinkKind, &str)) -> Result<()> {
        for env in envs {
            let Some(u) = self.stops_on(service, env, None, Some(link)).await? else { continue };
            let how = if u.starts { ". If the app doesn't need that link any more, unlink it and rotate again" } else { "" };
            return Err(Error::Conflict(format!("{}, so a deploy with the new credential would stop in {env}. Nothing was rotated{how}", u.why)));
        }
        Ok(())
    }

    /// What a deploy of `deployment` (None: of what's live) would stop on in `env`, with its
    /// variables as they are: asked before what can't be taken back is begun for it. `but`: a
    /// link that doesn't count.
    pub(crate) async fn stops_on(self: &Arc<Self>, service: &str, env: &str, deployment: Option<&str>, but: Option<(LinkKind, &str)>) -> Result<Option<live::Unread>> {
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await?;
        let of = deployment.or(row.active.as_deref()).unwrap_or_default();
        let mut vars = Box::pin(self.checked_vars(&svc.for_env(&row)?, &row, of)).await?;
        vars.missing.retain(|m| Some((m.kind, m.r#ref.as_str())) != but);
        Ok(vars.unread())
    }

    /// The same for a listing or a staleness check: a `roll://` reference is its text, never read
    /// (no secret decrypted, no read audited as the service for a person's page view).
    pub async fn listed_vars(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, deployment: &str) -> Result<ResolvedVars> {
        self.resolve_vars_as(svc, env, deployment, false, false).await
    }

    /// `mint`: a closed environment's placeholders made (an instance's variables); else its keys
    /// bound to hosts are markers with their binding, nothing made.
    async fn resolve_vars_as(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, deployment: &str, read_refs: bool, mint: bool) -> Result<ResolvedVars> {
        let mut vars: BTreeMap<String, (String, &'static str)> = BTreeMap::new();
        let port = svc.run.port.unwrap_or(8080);
        // The deployment's own size (a rollback's, roll.toml's), else what the next deploy takes.
        let run = match deployment.is_empty() {
            false => {
                let d = deployment.to_string();
                self.db(move |s| s.deployment(&d)).await.ok().map(|d| d.run)
            }
            true => None,
        }
        .unwrap_or_else(|| svc.for_env(env).map_or_else(|_| svc.run.clone(), |s| s.run));
        let roll = [
            ("PORT", port.to_string()),
            // The app server's workers for its instance's size (Heroku's): gunicorn, uvicorn and
            // Puma read it; the service's own value wins.
            ("WEB_CONCURRENCY", run.web_concurrency().to_string()),
            ("ROLL_SERVICE", svc.name.clone()),
            ("ROLL_SERVICE_ID", svc.id.clone()),
            ("ROLL_PROJECT", svc.project.clone()),
            ("ROLL_ENVIRONMENT", env.name.clone()),
            ("ROLL_DEPLOYMENT", deployment.to_string()),
            ("ROLL_PUBLIC_URL", self.url(&env.slug)),
            ("ROLL_PRIVATE_HOST", format!("{}.{}.internal", svc.name, env.name)),
        ];
        for (k, v) in roll {
            vars.insert(k.to_string(), (v, "roll"));
        }
        // A function on a schedule: each run calls its handler once and ends with its answer
        // (README, "Functions from the dashboard"), where a web function serves until it sleeps.
        if matches!(svc.source, Source::Upload { function: true }) && run.kind == RunType::Cron {
            vars.insert("ROLL_FUNCTION_ONCE".into(), ("1".into(), "roll"));
        }
        // What a repo's deployment was built from (Railway's `RAILWAY_GIT_*`, Render's
        // `RENDER_GIT_*`): an error tracker's release, a log's version.
        if let (Source::Repo { repo, .. }, Some(sources)) = (&svc.source, self.deps.sources.as_ref()) {
            if !deployment.is_empty() {
                let d = deployment.to_string();
                if let Ok(Some(sha)) = self.db(move |s| s.deployment(&d)).await.map(|d| d.revision) {
                    vars.insert("ROLL_GIT_COMMIT".into(), (sha, "roll"));
                }
            }
            let branch = match &env.branch {
                Some(b) => Some(b.clone()),
                None => sources.default_branch(repo).await.ok(),
            };
            if let Some(b) = branch {
                vars.insert("ROLL_GIT_BRANCH".into(), (b, "roll"));
            }
        }
        // A Git URL's: its environment's branch was resolved when it was made.
        if let Source::Git { url, .. } = &svc.source {
            if !deployment.is_empty() {
                let d = deployment.to_string();
                if let Ok(Some(sha)) = self.db(move |s| s.deployment(&d)).await.map(|d| d.revision) {
                    vars.insert("ROLL_GIT_COMMIT".into(), (sha, "roll"));
                }
            }
            if let Some(b) = &env.branch {
                vars.insert("ROLL_GIT_BRANCH".into(), (b.clone(), "roll"));
            }
            // A tag's deploy (`deploy_tags`): its name, for a tracker's release (Cloud Build's
            // `$TAG_NAME`).
            if !deployment.is_empty() {
                let d = deployment.to_string();
                if let Ok(Some(tag)) = self.db(move |s| s.deploy_git_tag(&d)).await {
                    vars.insert("ROLL_GIT_TAG".into(), (tag, "roll"));
                }
            }
            vars.insert("ROLL_GIT_URL".into(), (url.clone(), "roll"));
        }
        // An upload from a Git checkout (`roll up`; Vercel's `VERCEL_GIT_COMMIT_SHA` on a CLI
        // deploy): its commit and branch as a Git source's, and `ROLL_GIT_DIRTY=1` when its tree
        // had local changes. Never a remote URL: one can carry a credential.
        if matches!(svc.source, Source::Upload { .. }) && !deployment.is_empty() {
            let d = deployment.to_string();
            if let Ok((dep, git)) = self.db(move |s| Ok((s.deployment(&d)?, s.upload_git(&d)?))).await {
                if let Some(sha) = dep.revision {
                    vars.insert("ROLL_GIT_COMMIT".into(), (sha, "roll"));
                }
                let git = git.unwrap_or_default();
                if let Some(b) = git.branch {
                    vars.insert("ROLL_GIT_BRANCH".into(), (b, "roll"));
                }
                if git.dirty {
                    vars.insert("ROLL_GIT_DIRTY".into(), ("1".into(), "roll"));
                }
            }
        }
        // Traces turned on: the OpenTelemetry SDK's own variables, to this environment's address.
        let mut trace_endpoint = false;
        if let Some(base) = &self.cfg.otlp_base {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            if let Some(token) = self.db(move |s| s.trace_token(&sid, &e)).await? {
                let url = format!("{}{}{}/{}/{token}", base.trim_end_matches('/'), crate::public::OTLP, svc.id, env.name);
                vars.insert("OTEL_EXPORTER_OTLP_ENDPOINT".into(), (self.deps.runtime.reach(&url), "roll"));
                vars.insert("OTEL_EXPORTER_OTLP_PROTOCOL".into(), ("http/protobuf".into(), "roll"));
                vars.insert("OTEL_TRACES_EXPORTER".into(), ("otlp".into(), "roll"));
                // Traces and metrics go to roll; logs only when the app says so
                // (`OTEL_LOGS_EXPORTER=otlp` of its own): most apps also print them, and the
                // environment's log would hold each twice.
                vars.insert("OTEL_METRICS_EXPORTER".into(), ("otlp".into(), "roll"));
                vars.insert("OTEL_LOGS_EXPORTER".into(), ("none".into(), "roll"));
                vars.insert("OTEL_SERVICE_NAME".into(), (svc.name.clone(), "roll"));
                // Its token is a credential: never shown, as a sealed variable.
                trace_endpoint = true;
            }
        }
        // Runtime config: where its instances read it (a token URL on this listener, as traces'
        // intake), when the environment has one; sealed, as a credential.
        let mut config_url = false;
        if let Some(base) = &self.cfg.otlp_base {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            if let Some(token) = self.db(move |s| s.runtime_config_token(&sid, &e)).await? {
                let url = format!("{}{}{}/{}/{token}", base.trim_end_matches('/'), crate::public::CONFIG, svc.id, env.name);
                vars.insert("ROLL_CONFIG_URL".into(), (self.deps.runtime.reach(&url), "roll"));
                config_url = true;
            }
        }
        // Next.js's cache across instances (`next_cache`), for a build with roll's adapter in it;
        // its token sealed, as a credential. Never a closed environment's: a fork's code would
        // fill the fetch cache trusted deployments read.
        let mut next_cache = false;
        if !deployment.is_empty() && !env.egress.closed() {
            let d = deployment.to_string();
            // Never a view's with values of its own: what it caches (from a copy's data) would be
            // the environment's, shared with every deployment.
            let adapter = self.db(move |s| Ok(s.deployment(&d)?.plan.is_some_and(|p| p["next_cache"] == true) && s.deploy_overrides(&d)?.is_none())).await.unwrap_or(false);
            if adapter && let Some((url, token)) = self.next_cache_vars(&svc.id, &env.name).await? {
                vars.insert(crate::next_cache::URL_VAR.into(), (url, "roll"));
                vars.insert(crate::next_cache::TOKEN_VAR.into(), (token, "roll"));
                next_cache = true;
            }
        }
        // A site's functions service: where its edge functions' `context.next()` reaches the
        // site (this listener, as instances reach it; `crate::edge`), set at start so the runtime
        // makes it reachable.
        if svc.build.builder == crate::model::Builder::Functions
            && let Some(base) = &self.cfg.otlp_base
        {
            vars.insert("ROLL_EDGE_BASE".into(), (self.deps.runtime.reach(base.trim_end_matches('/')), "roll"));
            // Its site's runtime config, as `context.config` (the site is the service that made
            // this one to run its functions, kept by id: `Store::functions_of`).
            let me = svc.id.clone();
            let site = self.db(move |s| s.site_of_functions(&me)).await?;
            if let Some(site) = site {
                let (sid, e) = (site.id.clone(), env.name.clone());
                if let Some(token) = self.db(move |s| s.runtime_config_token(&sid, &e)).await? {
                    let url = format!("{}{}{}/{}/{token}", base.trim_end_matches('/'), crate::public::CONFIG, site.id, env.name);
                    vars.insert("ROLL_CONFIG_URL".into(), (self.deps.runtime.reach(&url), "roll"));
                    config_url = true;
                }
            }
        }
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let (links, own_data, branches, left_out, wrote, handed) = self.db(move |s| Ok((s.links_minted(&sid)?, s.env_data(&sid, &e)?, s.env_branches(&sid, &e)?, s.env_left_out(&sid, &e)?, s.link_keys(&sid, &e)?, s.links_handed_over(&sid)?))).await?;
        // A closed environment's keys bound to hosts come as placeholders its egress proxy swaps.
        let mut secret_notice = None;
        let resolved = match env.egress.closed() {
            true => self.deps.secrets.resolve_closed(&svc.project, &env.name, &svc.id, env.egress_by.as_deref(), mint).await.map(|c| {
                secret_notice = c.notice;
                c.vars
            }),
            false => self.deps.secrets.resolve(&svc.project, &env.name, &svc.id).await,
        };
        // Links whose keys roll apps wrote into the service's folder (docs/apps/links-in-secrets.md)
        // and roll secrets resolved, every one of them: roll secrets reads them, so roll apps
        // doesn't. Never in a preview or an environment with data of its own (their branches come
        // through roll apps), and never for a key someone else linked to the resource: a link
        // with any key missing (not written yet, waiting on a request, its resource gone) is read
        // by roll apps as before, and the folder's keys still win by name.
        let in_secrets: BTreeSet<(LinkKind, String)> = match &resolved {
            Ok(vs) if !env.ephemeral && !own_data => wrote
                .iter()
                .filter(|(_, w)| w.request.is_none() && !w.names.is_empty())
                .filter(|((k, r), w)| w.names.iter().all(|n| vs.iter().any(|s| s.folder && s.name == *n && s.link.as_ref().is_some_and(|(sk, sr)| sk == k.as_str() && sr == r))))
                .map(|(l, _)| l.clone())
                .collect(),
            _ => BTreeSet::new(),
        };
        let mut branch_notices = Vec::new();
        // A Postgres link's parts, each with the URL it was read from.
        let mut derived: BTreeMap<String, String> = BTreeMap::new();
        // The resources it links itself: in an environment with data of its own, each is its
        // branch or left out, so roll secrets' links to them are left out too.
        let own_links: BTreeSet<(&'static str, String)> = links.iter().filter(|l| l.0 != LinkKind::Service).map(|l| (l.0.as_str(), l.1.clone())).collect();
        // Links read here that didn't give their variables: their names where they're known, and
        // why. Which of them a deploy stops on is known once every variable is in.
        let mut lost: Vec<(LinkKind, String, Vec<String>, String)> = Vec::new();
        // Managed links whose keys in the folder didn't all resolve: the rest of their keys are
        // left out too, never half a link.
        let mut left_out_links: BTreeSet<(&'static str, String)> = BTreeSet::new();
        for (kind, r, prefix, minted) in links {
            if in_secrets.contains(&(kind, r.clone())) {
                // A deploy reading its keys from the folder: the link's shared credential may go.
                if mint && minted.is_some() && kind.issued_in_secrets() {
                    self.retire_shared(&svc.id, kind, &r).await;
                }
                continue;
            }
            // A preview (an ephemeral environment) never gets a resource's production variables:
            // roll previews sets the branched ones itself, by name; another service's URLs stay.
            if env.ephemeral && kind != LinkKind::Service {
                continue;
            }
            // Nor does an environment with data of its own: its branch's, or none yet; a kind
            // with no branches (tasks) is left out of it.
            if own_data && kind != LinkKind::Service && !kind.branches() {
                branch_notices.push(format!("{} {r} is left out of {}: it has data of its own, and a {} can't be branched", kind.as_str(), env.name, kind.as_str()));
                continue;
            }
            let read = if own_data && kind.branches() {
                match branches.iter().find(|(k, rr, _)| *k == kind && *rr == r) {
                    Some((_, _, m)) => Ok((m.vars.clone(), None)),
                    None => {
                        branch_notices.push(match left_out.iter().find(|n| n.kind == kind && n.r#ref == r) {
                            Some(n) if !n.failed => format!("{} {r} is left out of {}: {}", kind.as_str(), env.name, n.why),
                            Some(n) => format!("{} {r} has no copy in {}: its branch failed ({}); its variables are left out until a deploy makes one", kind.as_str(), env.name, n.why),
                            None => format!("{} {r} has no branch for {} yet: its variables are left out until a deploy makes one", kind.as_str(), env.name),
                        });
                        continue;
                    }
                }
            } else {
                match minted {
                    // A managed link whose shared credential went to roll secrets: here, where its
                    // keys are in the folder but didn't resolve (the resource deleted or not
                    // answering), its variables are left out; elsewhere (an environment made since,
                    // one whose move was refused) a deploy gets the link one again.
                    None if handed.contains(&(kind, r.clone())) => {
                        if let Some(w) = wrote.get(&(kind, r.clone())).filter(|w| w.request.is_none() && !w.names.is_empty()) {
                            branch_notices.push(format!("{} {r}'s keys in roll secrets didn't resolve, so its variables are left out", kind.as_str()));
                            left_out_links.insert((kind.as_str(), r.clone()));
                            lost.push((kind, r, w.names.clone(), "its keys in roll secrets didn't resolve".into()));
                            continue;
                        }
                        match self.remint(svc, kind, &r, mint).await {
                            Ok(m) => self.link_read(svc, kind, &r, &env.name, m).await,
                            Err(e) => Err(e),
                        }
                    }
                    minted => self.link_read(svc, kind, &r, &env.name, minted).await,
                }
            };
            match read {
                Ok((vs, short)) => {
                    // Its own credentials are there, what's read from the resource isn't.
                    // (People get what went wrong; how, with the addresses it may hold, is the
                    // trace's.)
                    if let Some(why) = short {
                        tracing::warn!(service = %svc.id, kind = kind.as_str(), r#ref = %r, error = %format!("{why:#}"), "apps: a link's resource couldn't be read");
                        branch_notices.push(format!("{} {r} couldn't be read, so only the link's own credentials are set: {why}", kind.as_str()));
                        lost.push((kind, r.clone(), self.link_names(kind, &r, &prefix).await, why.to_string()));
                    }
                    // Another service's names are the project network's: nothing to rewrite.
                    let mut vs: Vec<(String, String)> = vs.into_iter().map(|(k, v)| if kind == LinkKind::Service { (k, v) } else { let v = self.deps.runtime.reach(&v); (k, v) }).collect();
                    // From the URL the instance reaches.
                    derived.extend(integrations::pg_parts(kind, &mut vs).into_iter().map(|k| (format!("{prefix}{k}"), format!("{prefix}DATABASE_URL"))));
                    for (k, v) in vs {
                        vars.insert(format!("{prefix}{k}"), (v, "link"));
                    }
                }
                Err(e) => {
                    tracing::warn!(service = %svc.id, kind = kind.as_str(), r#ref = %r, error = %format!("{e:#}"), "apps: a link's variables couldn't be read");
                    // Said in the environment's log too: its variables are left out of what starts.
                    branch_notices.push(format!("{} {r}'s variables are left out: {e}", kind.as_str()));
                    // A preview goes without another service's (a template's database it has none
                    // of) on purpose.
                    if !env.ephemeral {
                        lost.push((kind, r.clone(), self.link_names(kind, &r, &prefix).await, e.to_string()));
                    }
                }
            }
        }
        let mut sensitive = BTreeSet::new();
        let (mut from_secrets, mut plain_secrets, mut in_folder) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        // A Postgres link's URL in the service's folder, and the parts roll apps made of it: a
        // link's as much as apps' own link variables are.
        let mut folder_linked: BTreeSet<String> = BTreeSet::new();
        // Roll secrets' keys of a linked resource (`SecretVar::link`).
        let mut secret_linked: BTreeSet<String> = BTreeSet::new();
        // Those parts, put in after every roll secrets key: a key of the same name (a root's
        // `PGPASSWORD` for another tool) wins over a part, as it does over a link's.
        let mut folder_parts: Vec<(String, String)> = Vec::new();
        let mut notices = branch_notices;
        notices.extend(secret_notice);
        let mut placeholders = BTreeMap::new();
        match resolved {
            Ok(secrets) => {
                let mut parents = Vec::new();
                for s in secrets {
                    if let Some(b) = &s.binding {
                        placeholders.insert(s.name.clone(), b.clone());
                    }
                    // An environment with data of its own never gets, through roll secrets, the
                    // credentials or address of a resource it links itself: they name the resource
                    // (production's database), and its branches come through its own links. Links
                    // to anything else (a SaaS key, an outside database) stay.
                    if own_data && s.link.as_ref().is_some_and(|(k, r)| own_links.iter().any(|(ok, or)| ok == k && or == r)) {
                        parents.push(s.name);
                        continue;
                    }
                    if s.folder && s.link.as_ref().is_some_and(|(k, r)| left_out_links.iter().any(|(ok, or)| ok == k && or == r)) {
                        continue;
                    }
                    if s.sensitive {
                        sensitive.insert(s.name.clone());
                    }
                    from_secrets.insert(s.name.clone());
                    if s.link.is_some() {
                        secret_linked.insert(s.name.clone());
                    }
                    if s.plain {
                        plain_secrets.insert(s.name.clone());
                    }
                    if s.folder {
                        in_folder.insert(s.name.clone());
                    }
                    // A linked resource's address, rewritten for the container as apps' own links.
                    let v = if s.link.is_some() { self.deps.runtime.reach(&s.value) } else { s.value };
                    // A Postgres link's URL moved into the folder: its parts as the link gave them
                    // (`PGHOST`…), from the URL the instance reaches.
                    if s.folder
                        && let Some(prefix) = s.name.strip_suffix("DATABASE_URL")
                        && s.link.as_ref().is_some_and(|(k, _)| k == LinkKind::Postgres.as_str())
                    {
                        let mut parts = vec![("DATABASE_URL".to_string(), v.clone())];
                        for k in integrations::pg_parts(LinkKind::Postgres, &mut parts) {
                            derived.insert(format!("{prefix}{k}"), s.name.clone());
                        }
                        folder_linked.insert(s.name.clone());
                        folder_parts.extend(parts.into_iter().filter(|(k, _)| k != "DATABASE_URL").map(|(k, pv)| (format!("{prefix}{k}"), pv)));
                    }
                    vars.insert(s.name, (v, "secret"));
                }
                for (k, pv) in folder_parts {
                    if from_secrets.contains(&k) {
                        derived.remove(&k);
                        continue;
                    }
                    vars.insert(k.clone(), (pv, "secret"));
                    from_secrets.insert(k.clone());
                    in_folder.insert(k.clone());
                    folder_linked.insert(k);
                }
                if !parents.is_empty() {
                    notices.push(format!("{} from roll secrets' links left out: {} has data of its own, and they reach resources it links itself (its branches come through its own links)", parents.join(", "), env.name));
                }
            }
            Err(e) => return Err(Error::Internal(format!("the project's {} secrets couldn't be read: {e}", env.name))),
        }
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let (own, mut sealed) = self.db(move |s| Ok((s.variables(&sid, &e)?, s.sealed_variables(&sid, &e)?))).await?;
        if trace_endpoint {
            sealed.insert("OTEL_EXPORTER_OTLP_ENDPOINT".into());
        }
        if config_url {
            sealed.insert("ROLL_CONFIG_URL".into());
        }
        if next_cache {
            sealed.insert(crate::next_cache::TOKEN_VAR.into());
        }
        // A web service's instances ask to stay awake for work after an answer (`ROLL_AWAKE_URL`),
        // with the environment's instance token: sealed, as the OIDC address.
        if let Some(base) = self.cfg.otlp_base.as_ref().filter(|_| svc.run.kind == crate::model::RunType::Web) {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            let token = self.db(move |s| s.oidc_token(&sid, &e)).await?;
            let url = format!("{}{}{}/{}/{token}", base.trim_end_matches('/'), crate::public::AWAKE, svc.id, env.name);
            vars.insert("ROLL_AWAKE_URL".into(), (self.deps.runtime.reach(&url), "roll"));
            sealed.insert("ROLL_AWAKE_URL".into());
        }
        // Where its instances push their profiles (`run.profiling`): the environment's instance
        // token on this listener, sealed, as the OIDC address.
        let profile_url = run.profiling && self.cfg.otlp_base.is_some();
        if let Some(base) = self.cfg.otlp_base.as_ref().filter(|_| run.profiling) {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            let token = self.db(move |s| s.oidc_token(&sid, &e)).await?;
            let url = format!("{}{}{}/{}/{token}", base.trim_end_matches('/'), crate::profiles::PATH, svc.id, env.name);
            vars.insert("ROLL_PROFILE_URL".into(), (self.deps.runtime.reach(&url), "roll"));
            sealed.insert("ROLL_PROFILE_URL".into());
        }
        // Where its instances read roll's OIDC tokens (`run.oidc_audiences`): a token URL on this
        // listener, sealed, as runtime config's; the first audience said too.
        if let (Some(base), Some(first)) = (&self.cfg.otlp_base, svc.run.oidc_audiences.first()) {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            let token = self.db(move |s| s.oidc_token(&sid, &e)).await?;
            let url = format!("{}{}{}/{}/{token}", base.trim_end_matches('/'), crate::public::OIDC, svc.id, env.name);
            vars.insert("ROLL_OIDC_URL".into(), (self.deps.runtime.reach(&url), "roll"));
            vars.insert("ROLL_OIDC_AUDIENCE".into(), (first.clone(), "roll"));
            sealed.insert("ROLL_OIDC_URL".into());
        }
        for (k, v) in own {
            vars.insert(k, (v, "service"));
        }
        // `roll://` references to roll secrets' keys, read as whoever chose them (audited there),
        // sealed: a value from roll secrets is shown only as they reveal it. One that
        // doesn't resolve fails the deploy; a preview's (copied from its base, naming the base's
        // environment) is left out, as an untrusted preview's secrets are.
        let mut refused = Vec::new();
        let refs: Vec<(String, String)> = vars.iter().filter(|(_, (v, s))| *s == "service" && crate::model::secret_ref_env(v).is_some()).map(|(k, (v, _))| (k.clone(), v.clone())).collect();
        let mut ref_texts = BTreeMap::new();
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let mut makers = if refs.is_empty() { BTreeMap::new() } else { self.db(move |s| s.variable_makers(&sid, &e)).await? };
        // Before a deploy reads them, its own environment's references kept before roll apps
        // bound them are bound to the person the audit log says set them, as their write would be.
        if read_refs && !env.ephemeral {
            self.bind_kept_refs(svc, &env.name, &refs, &mut makers).await;
        }
        let unbound_until = match refs.iter().any(|(k, r)| !makers.contains_key(k) && matches!(crate::model::secret_ref_env(r), Some(Ok(e)) if e == env.name)) {
            true => Some(self.db(|s| s.unbound_refs_until()).await?),
            false => None,
        };
        for (k, r) in refs {
            // A reference bound to its maker counts by its folder's digest as they may read it
            // too (no value): a change there, or the maker losing it, moves the fingerprint. The
            // same in a deploy and a listing, so both hash alike.
            let bound = match (crate::model::secret_ref_env(&r), makers.get(&k)) {
                (Some(Ok(_)), Some(maker)) => {
                    let d = self.deps.secrets.digest_as(&svc.project, &env.name, &svc.id, &r, maker).await.unwrap_or_else(|e| format!("refused: {e}"));
                    Some(format!("{r}#{d}"))
                }
                _ => None,
            };
            ref_texts.insert(k.clone(), bound.unwrap_or_else(|| r.clone()));
            if !read_refs {
                // Left out of a preview as a deploy leaves it out, so both hash the same.
                let ours = matches!(crate::model::secret_ref_env(&r), Some(Ok(e)) if e == env.name) && crate::model::secret_ref_folder_ok(&r, &svc.id);
                if env.ephemeral && !ours {
                    vars.remove(&k);
                    continue;
                }
                vars.insert(k.clone(), (r, "secret"));
                from_secrets.insert(k.clone());
                sealed.insert(k);
                continue;
            }
            let read = match crate::model::secret_ref_env(&r) {
                Some(Ok(e)) if e == env.name && !crate::model::secret_ref_folder_ok(&r, &svc.id) => Err("it names another service's folder".to_string()),
                // As whoever chose it may read it now.
                Some(Ok(e)) => match (makers.get(&k), unbound_until) {
                    (Some(maker), _) => self.deps.secrets.resolve_as(&svc.project, &env.name, &svc.id, &r, maker).await.map_err(|e| format!("{e:#}")),
                    // Its own environment's, kept before references were bound and set by nobody
                    // the audit log names: read as the service, as then, for the window only.
                    (None, Some(until)) if e == env.name => match self.store.now()? {
                        now if now < until => {
                            notices.push(format!("{k} ({r}): {}", unbound_ref_notice(until, now)));
                            self.deps.secrets.resolve_ref(&svc.project, &env.name, &svc.id, &r).await.map_err(|e| e.to_string())
                        }
                        now => Err(unbound_ref_notice(until, now)),
                    },
                    (None, _) => Err(format!("it names the {e} environment's secret and nobody is bound to it: set it again")),
                },
                Some(Err(e)) => Err(e.to_string()),
                None => continue,
            };
            match read {
                Ok(v) => {
                    vars.insert(k.clone(), (v, "secret"));
                    from_secrets.insert(k.clone());
                    sealed.insert(k);
                }
                Err(why) if env.ephemeral => {
                    tracing::info!(service = %svc.id, env = %env.name, variable = %k, "apps: a preview's roll:// reference is left out: {why}");
                    vars.remove(&k);
                }
                Err(why) => {
                    vars.remove(&k);
                    refused.push(format!("{k} ({r}): {why}"));
                }
            }
        }
        // A sensitive secret is as a sealed variable (unless the service's own takes its name).
        sealed.extend(sensitive.into_iter().filter(|k| vars.get(k).is_some_and(|(_, s)| *s == "secret")));
        // Reference variables, one level deep: against what resolved above, and other services'.
        let (unresolved, reads_folders) = self.fill_references(svc, &env.name, &mut vars, &mut sealed, &mut from_secrets).await;
        // A Node build with source maps: its stacks name the source's lines (joined to the app's
        // own `NODE_OPTIONS`; the agent's below joins after it).
        if !deployment.is_empty() {
            let d = deployment.to_string();
            if self.db(move |s| s.deployment(&d)).await.ok().and_then(|d| d.plan).is_some_and(|p| p["source_maps"] == true) {
                let own = vars.get("NODE_OPTIONS").map(|(v, _)| v.trim().to_string()).filter(|v| !v.is_empty());
                if !own.as_deref().is_some_and(|v| v.split_whitespace().any(|w| w == "--enable-source-maps")) {
                    vars.insert("NODE_OPTIONS".into(), (own.map_or_else(|| "--enable-source-maps".to_string(), |v| format!("{v} --enable-source-maps")), "roll"));
                }
            }
        }
        // The build's OpenTelemetry agent (`build.otel`), started only while its traces go to
        // roll: last, joined to the app's own value of the same variable.
        if trace_endpoint && !deployment.is_empty() {
            let d = deployment.to_string();
            let agent = self.db(move |s| s.deployment(&d)).await.ok().and_then(|d| d.plan).and_then(|p| p["otel"].as_str().map(str::to_string));
            let join = |own: Option<&(String, &'static str)>, ours: &str, sep: &str, first: bool| match own.map(|(v, _)| v.trim()).filter(|v| !v.is_empty()) {
                Some(v) if first => format!("{ours}{sep}{v}"),
                Some(v) => format!("{v}{sep}{ours}"),
                None => ours.to_string(),
            };
            // Joined to the app's own value, which keeps its source: a secret's stays one, so its
            // value is still redacted where the runtime prints it (a JVM's "Picked up …").
            let joined = |var: &str, ours: &str, sep: &str, first: bool, vars: &mut BTreeMap<String, (String, &'static str)>| {
                let src = vars.get(var).map_or("roll", |(_, s)| *s);
                let v = join(vars.get(var), ours, sep, first);
                vars.insert(var.into(), (v, src));
            };
            match agent.as_deref() {
                Some("node") => joined("NODE_OPTIONS", &format!("--require {}", apps_build::otel::NODE_REQUIRE), " ", false, &mut vars),
                Some("python") => joined("PYTHONPATH", apps_build::otel::PYTHON_PATH, ":", true, &mut vars),
                Some("java") => joined("JAVA_TOOL_OPTIONS", &format!("-javaagent:{}", apps_build::otel::JAVA_AGENT), " ", false, &mut vars),
                // The runtime loads one profiler: an app that names its own (another vendor's
                // agent), or says whether profiling is on, keeps its choice, and roll's isn't started.
                Some("dotnet") if !["CORECLR_PROFILER", "CORECLR_ENABLE_PROFILING"].iter().any(|k| vars.get(*k).is_some_and(|(v, _)| !v.trim().is_empty())) => {
                    for (k, v) in apps_build::otel::DOTNET_VARS {
                        vars.insert(k.into(), (v.into(), "roll"));
                    }
                    joined("DOTNET_STARTUP_HOOKS", apps_build::otel::DOTNET_HOOK, ":", true, &mut vars);
                }
                _ => {}
            }
        }
        // The build's profiler (`run.profiling`), started while it has an address to push to:
        // joined after the app's own value, as the OpenTelemetry agent.
        if profile_url && !deployment.is_empty() {
            let d = deployment.to_string();
            let agent = self.db(move |s| s.deployment(&d)).await.ok().and_then(|d| d.plan).and_then(|p| p["profiler"].as_str().map(str::to_string));
            let (var, ours, sep, first) = match agent.as_deref() {
                Some("node") => ("NODE_OPTIONS", format!("--require {}", apps_build::profiling::NODE_START), " ", false),
                Some("python") => ("PYTHONPATH", apps_build::profiling::PYTHON_PATH.to_string(), ":", true),
                _ => ("", String::new(), "", false),
            };
            if !var.is_empty() {
                let src = vars.get(var).map_or("roll", |(_, s)| *s);
                let v = match vars.get(var).map(|(v, _)| v.trim()).filter(|v| !v.is_empty()) {
                    Some(v) if first => format!("{ours}{sep}{v}"),
                    Some(v) => format!("{v}{sep}{ours}"),
                    None => ours,
                };
                vars.insert(var.into(), (v, src));
            }
        }
        // After the agent's join: a value roll composed says so.
        let sources = vars.iter().map(|(k, (_, s))| (k.clone(), *s)).collect();
        // A placeholder the service's own variable of the same name replaced isn't one.
        placeholders.retain(|k, _| vars.get(k).is_some_and(|(_, s)| *s == "secret"));
        // A part the service's own variable of the same name replaced isn't one; and when its URL
        // was replaced (the service's own, roll secrets'), its parts would name another database
        // than the URL the instance gets: left out.
        let link_set = |vars: &BTreeMap<String, (String, &'static str)>, k: &str| vars.get(k).is_some_and(|(_, s)| *s == "link" || (*s == "secret" && folder_linked.contains(k)));
        let gone: Vec<String> = derived.iter().filter(|(_, url)| !link_set(&vars, url)).map(|(k, _)| k.clone()).collect();
        for k in &gone {
            if link_set(&vars, k) {
                vars.remove(k);
            }
            derived.remove(k);
        }
        let derived: BTreeSet<String> = derived.into_keys().filter(|k| link_set(&vars, k)).collect();
        // A folder key the service's own variable replaced isn't one.
        in_folder.retain(|k| vars.get(k).is_some_and(|(_, s)| *s == "secret"));
        // An instance's variables resolved from the service's folder: a move into it is
        // confirmed, and the old sealed copies go.
        if read_refs && mint {
            let (sid, e) = (svc.id.clone(), env.name.clone());
            if self.db(move |s| s.confirm_move(&sid, &e)).await.unwrap_or(false) {
                self.logs.sink(format!("env:{}/{}", svc.id, env.name), crate::logs::Stream::System).line(format!("variables: resolved from roll secrets' {}; roll apps' own copies of the moved ones are deleted", crate::model::service_folder(&svc.id)));
            }
        }
        let linked = vars.iter().filter(|(k, (_, s))| *s == "link" || (*s == "secret" && (secret_linked.contains(*k) || folder_linked.contains(*k)))).map(|(k, _)| k.clone()).collect();
        // A lost link whose every variable is there some other way (the service's own, roll
        // secrets') is missed by nobody.
        let mut missing = Vec::new();
        for (kind, r, names, why) in lost {
            let gone: Vec<&str> = names.iter().filter(|n| !vars.contains_key(*n)).map(String::as_str).collect();
            if !gone.is_empty() || names.is_empty() {
                let what = if gone.is_empty() { "the variables".to_string() } else { gone.join(", ") };
                let said = format!("{what} of the link to {} couldn't be read: {why}", self.link_label(svc, kind, &r).await);
                missing.push(Missing { kind, r#ref: r, said });
            }
        }
        Ok(ResolvedVars { vars: vars.into_iter().map(|(k, (v, _))| (k, v)).collect(), sources, unresolved, refused, missing, ref_texts, sealed, from_secrets, plain_secrets, in_folder, notices, placeholders, derived, reads_folders, linked })
    }

    /// `svc`'s references to `env`'s own secrets that nobody is bound to (kept before roll apps
    /// bound them), each bound to the person the audit log says last set it
    /// ([`crate::store::Store::variable_setter`]: a `usr_…`, never a token or the operator) as their
    /// write would be now ([`integrations::SecretSource::bind_ref_person`]), into `makers`, each in
    /// the audit trail (`audit.variables.bound`, committed with the binding). One
    /// nobody is named for, or whose person roll secrets refuses, stays unbound: never a guessed
    /// maker. It isn't tried again until the variable is written ([`crate::store::Store::note_bind_tried`]).
    async fn bind_kept_refs(self: &Arc<Self>, svc: &ServiceRow, env: &str, refs: &[(String, String)], makers: &mut BTreeMap<String, String>) {
        let mut tried = None;
        for (k, r) in refs {
            if makers.contains_key(k) || !matches!(crate::model::secret_ref_env(r), Some(Ok(e)) if e == env) || !crate::model::secret_ref_folder_ok(r, &svc.id) {
                continue;
            }
            if tried.is_none() {
                let (sid, e) = (svc.id.clone(), env.to_string());
                tried = Some(self.db(move |s| s.bind_tried(&sid, &e)).await.unwrap_or_default());
            }
            if tried.as_ref().is_some_and(|t| t.get(k) == Some(r)) {
                continue;
            }
            let untried = async || {
                let (sid, e, n, rf) = (svc.id.clone(), env.to_string(), k.clone(), r.clone());
                if let Err(e) = self.db(move |s| s.note_bind_tried(&sid, &e, &n, &rf)).await {
                    tracing::warn!(service = %svc.id, %env, variable = %k, "apps: noting a reference that stays unbound: {e}");
                }
            };
            let (sid, e, n) = (svc.id.clone(), env.to_string(), k.clone());
            let user = match self.db(move |s| s.variable_setter(&sid, &e, &n)).await {
                Ok(Some(user)) if user.starts_with("usr_") => user,
                Ok(_) => {
                    untried().await;
                    continue;
                }
                Err(_) => continue,
            };
            let maker = match self.deps.secrets.bind_ref_person(&user, &svc.project, &svc.id, r, env).await {
                Ok(m) => m,
                Err(why) => {
                    tracing::info!(service = %svc.id, %env, variable = %k, %user, "apps: a reference kept before makers stays unbound: {why:#}");
                    untried().await;
                    continue;
                }
            };
            let (sid, e, n, rf, m) = (svc.id.clone(), env.to_string(), k.clone(), r.clone(), maker.clone());
            // In the audit trail with the binding's own write: roll bound it (no actor), not the
            // person, so an admin tells it from one they made.
            let entry = Audit::service("variables.bound", &svc.id, env, None, json!({ "variable": k, "person": user, "from": "roll apps' audit log (its last writer), at the first deploy after the upgrade that binds references" }));
            match self.audited([entry], move |s| s.keep_variable_maker(&sid, &e, &n, &rf, &m)).await {
                Ok(true) => {
                    makers.insert(k.clone(), maker);
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(service = %svc.id, %env, variable = %k, "apps: keeping a reference's maker: {e}"),
            }
        }
    }

    /// Fill the `${{ … }}` in the service's own variables ([`refs`]); what named nothing, and what
    /// each read of another service's roll secrets folder ([`ResolvedVars::reads_folders`]). A
    /// reference that reads a sealed value is sealed too (`sealed`): it would show it. One that
    /// reads a value from roll secrets is one of `from_secrets`: a secret as that value is.
    async fn fill_references(self: &Arc<Self>, svc: &ServiceRow, env: &str, vars: &mut BTreeMap<String, (String, &'static str)>, sealed: &mut BTreeSet<String>, from_secrets: &mut BTreeSet<String>) -> (Vec<String>, BTreeMap<String, Vec<(String, String)>>) {
        let mut reads_folders = BTreeMap::new();
        let referring: Vec<String> = vars.iter().filter(|(_, (v, s))| *s == "service" && v.contains("${{")).map(|(k, _)| k.clone()).collect();
        if referring.is_empty() {
            return (Vec::new(), reads_folders);
        }
        let own: HashMap<String, String> = vars.iter().map(|(k, (v, _))| (k.clone(), v.clone())).collect();
        let own_secret: BTreeSet<String> = vars.iter().filter(|(k, (_, s))| *s == "secret" && from_secrets.contains(*k)).map(|(k, _)| k.clone()).collect();
        // Another service's: by name in this project, the same environment.
        let mut others: HashMap<String, Option<ServiceValues>> = HashMap::new();
        for k in &referring {
            for (r, _) in refs::refs(&vars[k].0) {
                if let Some(name) = r.service.filter(|n| !others.contains_key(*n) && *n != svc.name) {
                    let found = self.service_values(&svc.project, name, env).await;
                    others.insert(name.to_string(), found);
                }
            }
        }
        let mut unresolved = Vec::new();
        let own_sealed = sealed.clone();
        for k in referring {
            let (mut reads_sealed, mut reads_secret, mut folders) = (false, false, Vec::new());
            let (filled, missing) = refs::fill(&vars[&k].0, |r| match r.service {
                Some(n) if n != svc.name => {
                    let o = others.get(n).and_then(|o| o.as_ref())?;
                    let v = o.values.get(r.var).cloned()?;
                    reads_sealed |= o.sealed.contains(r.var);
                    if o.folder.contains(r.var) {
                        folders.push((o.id.clone(), r.var.to_string()));
                    }
                    Some(v)
                }
                _ => {
                    let v = own.get(r.var).cloned()?;
                    reads_sealed |= own_sealed.contains(r.var);
                    reads_secret |= own_secret.contains(r.var);
                    Some(v)
                }
            });
            unresolved.extend(missing.into_iter().map(|m| format!("{k}: {m}")));
            if reads_sealed {
                sealed.insert(k.clone());
            }
            // The service's own variable took the name: a secret only by what it reads.
            from_secrets.remove(&k);
            if reads_secret || !folders.is_empty() {
                from_secrets.insert(k.clone());
            }
            if !folders.is_empty() {
                reads_folders.insert(k.clone(), folders);
            }
            vars.insert(k, (filled, "reference"));
        }
        (unresolved, reads_folders)
    }

    /// What another service of `project` offers a reference in `env`: its own variables (as its
    /// deploy reads them, [`Apps::own_values`]), and `PORT`, `ROLL_PRIVATE_HOST` and
    /// `ROLL_PUBLIC_URL`, and which of them are sealed. None: no such service or environment.
    async fn service_values(self: &Arc<Self>, project: &str, name: &str, env: &str) -> Option<ServiceValues> {
        let (p, n, e) = (project.to_string(), name.to_string(), env.to_string());
        let (svc, row) = self
            .db(move |s| {
                let Some(svc) = s.services(Some(&p))?.into_iter().find(|x| x.name == n) else { return Ok(None) };
                let row = s.environment(&svc.id, &e)?;
                Ok(Some((svc, row)))
            })
            .await
            .ok()
            .flatten()?;
        let (own, sealed, folder) = match self.own_values(&svc, Some(&row)).await {
            Ok(v) => v,
            Err(e) => {
                // Said where it's read: the reference names nothing, and the deploy's log says so.
                tracing::warn!(service = %svc.id, env, error = %e, "apps: a referenced service's variables couldn't be read from roll secrets");
                return None;
            }
        };
        let mut out: HashMap<String, String> = own.into_iter().collect();
        let port = match row.active.clone() {
            Some(a) => self.db(move |s| s.deployment(&a)).await.ok().and_then(|d| d.run.port),
            None => None,
        };
        out.insert("PORT".into(), port.or(svc.run.port).unwrap_or(8080).to_string());
        out.insert("ROLL_PRIVATE_HOST".into(), format!("{}.{env}.internal", svc.name));
        if svc.run.public {
            out.insert("ROLL_PUBLIC_URL".into(), self.url(&row.slug));
        }
        Some(ServiceValues { id: svc.id, values: out, sealed, folder })
    }

    /// `svc`'s own variables in `row`'s environment as its own deploy reads them: its roll secrets
    /// folder (`/services/<id>`, through the same resolve as the service itself, audited as it),
    /// then roll apps' own rows over it. What another service reads of it (a template's link, a
    /// `${{ svc.NAME }}`): once its variables move, roll apps' rows no longer hold them. Never the
    /// environment's root (the reader gets that itself), never a closed environment's key bound to
    /// hosts (a placeholder only its own instances may swap). And which are sealed (roll apps'
    /// sealed ones and the folder's `sensitive` keys), and which come from the folder.
    async fn own_values(self: &Arc<Self>, svc: &ServiceRow, row: Option<&EnvRow>) -> anyhow::Result<(BTreeMap<String, String>, BTreeSet<String>, BTreeSet<String>)> {
        let Some(row) = row else { return Ok(Default::default()) };
        let (sid, e) = (svc.id.clone(), row.name.clone());
        let (own, own_sealed) = self.db(move |s| Ok((s.variables(&sid, &e)?, s.sealed_variables(&sid, &e)?))).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let folder = match row.egress.closed() {
            true => self.deps.secrets.resolve_closed(&svc.project, &row.name, &svc.id, row.egress_by.as_deref(), false).await?.vars,
            false => self.deps.secrets.resolve(&svc.project, &row.name, &svc.id).await?,
        };
        let (mut out, mut sealed, mut from_folder) = (BTreeMap::new(), BTreeSet::new(), BTreeSet::new());
        // A link's keys aren't the service's own variables: another service reads its links' only
        // through links of its own (they'd be a credential no one asked roll secrets for).
        for s in folder.into_iter().filter(|s| s.folder && s.binding.is_none() && s.link.is_none()) {
            if s.sensitive {
                sealed.insert(s.name.clone());
            }
            from_folder.insert(s.name.clone());
            out.insert(s.name, s.value);
        }
        for (k, v) in own {
            sealed.remove(&k);
            from_folder.remove(&k);
            out.insert(k, v);
        }
        sealed.extend(own_sealed);
        Ok((out, sealed, from_folder))
    }

    /// Before values with references are stored: every other service they name is the
    /// project's, and the caller may see its values (a token's `reveal` on it, as reading them
    /// would need, and roll secrets' own reveal of what they read of its folder): a reference is
    /// a way to read them.
    pub async fn check_references(self: &Arc<Self>, project: &str, own: &str, env: &str, values: &[&str], who: integrations::Asker<'_>) -> Result<()> {
        let mut names: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for (r, _) in values.iter().flat_map(|v| refs::refs(v)) {
            if let Some(n) = r.service.filter(|n| *n != own) {
                names.entry(n).or_default().insert(r.var);
            }
        }
        for (name, read) in names {
            let (p, n) = (project.to_string(), name.to_string());
            let Some(target) = self.db(move |s| Ok(s.services(Some(&p))?.into_iter().find(|x| x.name == n))).await? else {
                return Err(Error::BadRequest(format!("${{{{ {name}.… }}}} names no service of this project")));
            };
            // A grant decides whenever there is one: rolld's gate puts the operator marker beside
            // an operator's token, narrowed by its rules, so the marker alone would read as all.
            if let Some(g) = who.grant {
                let resource = roll_auth::scope::Resource { product: "apps".into(), id: Some(target.id.clone()), project: Some(project.to_string()), environment: Some(env.to_string()), protected: self.env_protected(&target.id, env), ..Default::default() };
                if g.allows(&resource, roll_auth::scope::Action::Reveal) != roll_auth::scope::Outcome::Allow {
                    return Err(Error::Forbidden(format!("a reference to {name}'s variables needs reveal on {name}")));
                }
            }
            // What it reads of the target's folder (roll apps' own variable of a name wins), as
            // revealing them there would ask roll secrets. Names only: no value is read.
            let (tid, e) = (target.id.clone(), env.to_string());
            let own_names = self.db(move |s| s.variables(&tid, &e)).await?;
            let keys = self.deps.secrets.service_keys(project, env, &target.id).await.map_err(|e| Error::Unavailable(format!("roll secrets couldn't list {name}'s keys: {e}")))?;
            let folder: Vec<String> = keys.into_iter().filter(|k| k.folder && k.link.is_none() && read.contains(k.name.as_str()) && !own_names.contains_key(&k.name)).map(|k| k.name).collect();
            let ask = integrations::Reveal { keys: &[], folder_keys: &folder, refs: &[], sensitive: true };
            if !folder.is_empty() && !self.deps.secrets.may_reveal(who, project, env, &[(&target.id, ask)]).await.map_err(|e| integrations::StepUp::or(e, |e| Error::Unavailable(format!("roll secrets: {e}"))))? {
                return Err(Error::Forbidden(format!("a reference to {name}'s {} reads roll secrets, which you may not reveal in {env}", folder.join(", "))));
            }
        }
        Ok(())
    }

    /// Whether `who` may see what `shown` names in the clear: `service`'s own from roll secrets,
    /// and each other service's folder keys its references read, as that service: asked of roll
    /// secrets as one, so one approved reveal covers the whole answer. 403 `step_up_required` when
    /// roll secrets asks `who` to confirm it's them first, 403 `reveal_approval_required` when
    /// their reveals there wait on another person's approval.
    async fn may_reveal_shown(self: &Arc<Self>, who: integrations::Asker<'_>, project: &str, env: &str, service: &str, shown: &Shown, sensitive: bool) -> Result<bool> {
        let asked = |e| integrations::StepUp::or(e, |e| Error::Unavailable(format!("roll secrets: {e}")));
        let others: Vec<(&str, Vec<String>)> = shown.others.iter().map(|(id, keys)| (id.as_str(), keys.iter().cloned().collect())).collect();
        let mut asks: Vec<(&str, integrations::Reveal<'_>)> = Vec::new();
        if !shown.keys.is_empty() || !shown.folder.is_empty() || !shown.refs.is_empty() {
            asks.push((service, shown.reveal(sensitive)));
        }
        asks.extend(others.iter().map(|(id, folder)| (*id, integrations::Reveal { keys: &[], folder_keys: folder, refs: &[], sensitive })));
        if asks.is_empty() {
            return Ok(true);
        }
        // Where to ask, for the dashboard: the environment the approval is asked in (a lasting
        // one's names its own).
        self.deps.secrets.may_reveal(who, project, env, &asks).await.map_err(asked).map_err(|e| match e {
            Error::ApprovalRequired(mut a) => {
                let at = a.lasting.as_ref().and_then(|l| l["environment"].as_str()).unwrap_or(env).to_string();
                a.link.get_or_insert_with(|| reveal_request_link(project, &at, None, &[]));
                Error::ApprovalRequired(a)
            }
            e => e,
        })
    }

    /// The web service named `name` in `service`'s project (a site's `service:` rewrite), looked
    /// up at most every 30 s (a miss every 2 s).
    /// [`store::Store::functions_of`], cached as [`Self::project_service`] is (under a name no
    /// service has, [`FUNCTIONS_OF`]): the site's
    /// functions service, for each request to one of its edge paths.
    /// `id` kept as `site`'s functions service ([`crate::store::Store::keep_functions`]), its edge paths going
    /// there at once (not after the last answer kept for 30 s).
    pub(crate) async fn keep_functions(self: &Arc<Self>, site: &str, id: &str) -> Result<()> {
        let (s2, i) = (site.to_string(), id.to_string());
        self.db(move |s| s.keep_functions(&s2, &i)).await?;
        self.service_names.lock().remove(&(site.to_string(), FUNCTIONS_OF.to_string()));
        Ok(())
    }

    pub(crate) async fn functions_service(self: &Arc<Self>, site: &str) -> Option<String> {
        let key = (site.to_string(), FUNCTIONS_OF.to_string());
        if let Some((at, id)) = self.service_names.lock().get(&key)
            && at.elapsed() < Duration::from_secs(if id.is_some() { 30 } else { 2 })
        {
            return id.clone();
        }
        let sid = site.to_string();
        let id = self.db(move |s| s.functions_of(&sid)).await.ok().flatten();
        let mut m = self.service_names.lock();
        if m.len() > 10_000 {
            m.clear();
        }
        m.insert(key, (std::time::Instant::now(), id.clone()));
        id
    }

    pub(crate) async fn project_service(self: &Arc<Self>, service: &str, name: &str) -> Option<String> {
        let key = (service.to_string(), name.to_string());
        // A miss a moment only: a service made just now answers at once.
        if let Some((at, id)) = self.service_names.lock().get(&key)
            && at.elapsed() < Duration::from_secs(if id.is_some() { 30 } else { 2 })
        {
            return id.clone();
        }
        let (sid, n) = key.clone();
        let id = self
            .db(move |s| {
                let svc = s.service(&sid)?;
                Ok(s.services(Some(&svc.project))?.into_iter().find(|x| x.name == n && x.run.kind == RunType::Web).map(|x| x.id))
            })
            .await
            .ok()
            .flatten();
        let mut m = self.service_names.lock();
        if m.len() > 10_000 {
            m.clear();
        }
        m.insert(key, (std::time::Instant::now(), id.clone()));
        id
    }

    /// What reads a job's output or opens a shell needs when the environment has values from
    /// roll secrets (a job may print them, a shell reads them all, sensitive and `roll://` ones
    /// too): roll secrets would show `who` every one of them.
    pub async fn check_secret_reveal(self: &Arc<Self>, service: &str, env: &str, who: integrations::Asker<'_>) -> Result<()> {
        let (svc, row) = self.service_env(service, env).await?;
        let r = self.listed_vars(&svc, &row, row.active.as_deref().unwrap_or("")).await?;
        let shown = r.secrets_shown(true);
        if !shown.is_empty() && !self.may_reveal_shown(who, &svc.project, env, &svc.id, &shown, true).await? {
            return Err(Error::Forbidden(format!("this environment's values come from roll secrets, which you may not reveal in {env} (a shell or a job's output shows them)")));
        }
        Ok(())
    }

    /// 403 `step_up_required` when revealing `env`'s values as `…/variables/values` does would
    /// ask `who` to confirm it's them first (roll secrets' step-up environments): what copies its
    /// values elsewhere asks it too, so a copy is never a way past it. Only the step-up: whether
    /// they may reveal there at all is the gate's (`copies_from`).
    pub async fn need_fresh_to_reveal(self: &Arc<Self>, service: &str, env: &str, who: integrations::Asker<'_>) -> Result<()> {
        let (svc, row) = self.service_env(service, env).await?;
        let r = self.listed_vars(&svc, &row, row.active.as_deref().unwrap_or("")).await?;
        let mut shown = r.secrets_shown(false);
        shown.refs.clear();
        if shown.is_empty() {
            return Ok(());
        }
        // A copy is a reveal too where approved reveals are asked: it waits on one as well.
        match self.may_reveal_shown(who, &svc.project, env, &svc.id, &shown, false).await {
            Err(e @ (Error::StepUpRequired(_) | Error::ApprovalRequired(..))) => Err(e),
            _ => Ok(()),
        }
    }

    /// A `mirror`'s or `split`'s target: another environment of this service. Production's sends
    /// its visitors' requests there, so never to a preview (`pv-`, ephemeral) or an untrusted one,
    /// which run code from outside the repo or on a lower bar (review 30, finding 5).
    async fn check_split_target(self: &Arc<Self>, service: &str, env: &str, target: &str, what: &str) -> Result<()> {
        let (sid, other) = (service.to_string(), target.to_string());
        let Ok((row, access)) = self.db(move |s| Ok((s.environment(&sid, &other)?, s.access(&sid, &other)?))).await else {
            return Err(Error::BadRequest(format!("{what}: this service has no environment {target}")));
        };
        if env == PRODUCTION && (target.starts_with("pv-") || row.ephemeral || access.is_some_and(|a| a.untrusted)) {
            return Err(Error::BadRequest(format!("{what}: production's visitors go only to another of its own environments, never a preview ({target})")));
        }
        Ok(())
    }

    /// Changing the code production runs, or running other code there (review 30, finding 1): it
    /// runs with every production value, so it asks what a job or an exec asks. A fresh session,
    /// `reveal` on production as well as `deploy` (the second action inside the request, as
    /// rolld's gate would decide it: a `deploy`-only token is refused), and roll secrets' reveal
    /// rule there.
    pub async fn check_production_code(self: &Arc<Self>, project: &str, service: &str, gate: ProductionCode<'_>) -> Result<()> {
        gate.fresh?;
        if !(gate.reveals)(&gate_resource(project, Some(service), PRODUCTION, false, Some(true))) {
            return Err(Error::Forbidden(format!("{} needs reveal on production as well as deploy: it can choose what runs there, and that runs with every production value", gate.what)));
        }
        self.check_secret_reveal_if_there(service, PRODUCTION, gate.who).await
    }

    /// Whether a data copy into `env` (or its cutover) writes into production's database, so it
    /// asks [`Self::check_production_code`] (review 34, finding 1): production's own, and any other
    /// environment without data of its own (`data: "branch"`) whose service links data, because
    /// its copy's target is the linked resource itself, which a production uses (this service's,
    /// or another's that links it: deleting this one's production changes nothing; review 35,
    /// finding 1). That is [`store::Store::env_protected`], the one predicate the gate's resolver
    /// and members' rules ask too. A preview (ephemeral) is never a copy's target.
    pub async fn copy_targets_production(self: &Arc<Self>, service: &str, env: &str) -> Result<bool> {
        let (sid, e, resources) = (service.to_string(), env.to_string(), self.deps.resources.clone());
        self.db(move |s| s.env_protected(&sid, &e, &|p, k, r| masked_under(&resources, p, k, r))).await
    }

    /// [`Self::check_secret_reveal`] where `env` is there already: a deploy that makes it has no
    /// values to show yet.
    pub async fn check_secret_reveal_if_there(self: &Arc<Self>, service: &str, env: &str, who: integrations::Asker<'_>) -> Result<()> {
        let (sid, e) = (service.to_string(), env.to_string());
        match self.db(move |s| s.environment_if(&sid, &e)).await? {
            Some(_) => self.check_secret_reveal(service, env, who).await,
            None => Ok(()),
        }
    }

    /// The environment's variables: masked, or (`reveal`: who asks) in the clear. A value from
    /// roll secrets is shown only to whom roll secrets would show it; otherwise the reveal is a
    /// 403 naming them, never a partial answer.
    pub async fn variables(self: &Arc<Self>, service: &str, env: &str, reveal: Option<integrations::Asker<'_>>) -> Result<Value> {
        let (svc, row) = self.service_env(service, env).await?;
        let r = self.listed_vars(&svc, &row, row.active.as_deref().unwrap_or("")).await?;
        if let Some(who) = reveal {
            // Sealed ones (sensitive, `roll://`) are left out for everyone, so they need no one's
            // leave; every other one, as roll secrets would show it to them.
            let mut shown = r.secrets_shown(false);
            shown.refs.clear();
            if !shown.is_empty() && !self.may_reveal_shown(who, &svc.project, env, &svc.id, &shown, false).await? {
                let names: Vec<&String> = shown.keys.iter().chain(&shown.folder).chain(&shown.via).collect();
                return Err(Error::Forbidden(format!("{} come from roll secrets, which you may not reveal in {env}", names.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", "))));
            }
            // A sealed one is never in the clear, to anyone.
            let m: serde_json::Map<String, Value> = r.vars.into_iter().filter(|(k, _)| !r.sealed.contains(k)).map(|(k, v)| (k, Value::String(v))).collect();
            return Ok(Value::Object(m));
        }
        // A reference's template is names, not a value: shown, and what an edit starts from.
        let (sid, e) = (service.to_string(), env.to_string());
        let (raw, files, runtime, store) = self.db(move |s| Ok((s.variables(&sid, &e)?, s.variable_files(&sid, &e)?, s.runtime_only(&sid, &e)?, s.env_store(&sid, &e)?))).await?;
        let folder = crate::model::service_folder(&svc.id);
        let vars: Vec<VarView> = r
            .vars
            .iter()
            .map(|(k, v)| {
                let source = r.sources.get(k).copied().unwrap_or("service");
                // roll's own values aren't secret.
                let sealed = r.sealed.contains(k);
                let masked = if sealed { SEALED_MASK.to_string() } else if source == "roll" { v.clone() } else { mask(v) };
                let reference = (source == "reference").then(|| raw.get(k).cloned()).flatten();
                // Where a value from roll secrets comes from: the environment's root or the
                // service's own folder (a `roll://` one names its own).
                let path = (source == "secret" && !r.ref_texts.contains_key(k)).then(|| if r.in_folder.contains(k) { folder.clone() } else { "/".to_string() });
                VarView { name: k.clone(), masked, source, reference, sealed, file: files.get(k).cloned(), runtime_only: runtime.contains(k), path }
            })
            .collect();
        // Where its variables live: roll apps until they move (`available`: they can), then the
        // service's folder.
        let state = store.as_ref().map_or("apps", |s| match s.state {
            crate::store::EnvStoreState::Declined => "apps",
            s => s.as_str(),
        });
        let available = !row.ephemeral && self.deps.secrets.folder_available(&svc.project, env, &svc.id).await;
        let request = store.as_ref().and_then(|s| s.request.clone()).filter(|_| state == "requested");
        Ok(json!({ "vars": vars, "store": { "folder": folder, "state": state, "available": available, "request": request } }))
    }

    /// Move `env`'s plain variables into the service's own roll secrets folder (`/services/<id>`;
    /// docs/apps/README.md, "roll secrets as the env store"), as `who`: one change made with their
    /// grant, never the operator's for them, so it's audited as theirs and approved wherever a
    /// protected environment or a folder policy asks (a change request opened as them: the
    /// variables stay as they are until it's applied). What can't move stays roll apps' own, each
    /// with why: a reference (`${{ … }}`, `roll://`), a file, a runtime-only one. Another
    /// service's `${{ <this>.NAME }}` and a link to a template's database read the folder too
    /// ([`Apps::own_values`]). Refused, the variables stay untouched, and the answer says why (in
    /// words that hold no value). Once written they're read from the folder; the old sealed copies
    /// go when an instance's variables resolve from it ([`Store::confirm_move`]).
    ///
    /// `auto`: a deploy asking, which goes on whatever this says: nothing to say is None, an
    /// environment roll secrets doesn't hold stays roll apps' own quietly, a request that ended
    /// unapplied isn't asked again, and neither is a caller roll secrets refused, until the
    /// variables change or a move is asked for ([`Store::refused_move`]).
    pub async fn move_variables(self: &Arc<Self>, service: &str, env: &str, who: integrations::Asker<'_>, by: Option<String>, auto: bool) -> Result<Option<Value>> {
        use crate::store::EnvStoreState as St;
        use integrations::{FolderWrite, RequestState};
        let (svc, row) = self.service_env(service, env).await?;
        let folder = crate::model::service_folder(&svc.id);
        if row.ephemeral {
            return if auto { Ok(None) } else { Err(Error::BadRequest(format!("{env} is a preview's environment: its variables are its base's"))) };
        }
        let (sid, e) = (svc.id.clone(), env.to_string());
        let store = self.db(move |s| s.env_store(&sid, &e)).await?;
        let log = self.logs.sink(format!("env:{}/{env}", svc.id), crate::logs::Stream::System);
        let caller = caller_of(who);
        match store {
            Some(s) if s.state == St::Folder || s.state == St::Moved => {
                // Its links follow where they aren't yet (moved before links could be).
                let links = self.move_links(&svc, &row, who, None, by.clone(), auto).await?;
                if auto {
                    return Ok(links);
                }
                let mut a = json!({ "state": s.state.as_str(), "folder": folder, "moved": s.names });
                if let Some(l) = links {
                    a["links"] = l["links"].clone();
                    for k in ["request", "refused"] {
                        if !l[k].is_null() {
                            a[k] = l[k].clone();
                        }
                    }
                }
                return Ok(Some(a));
            }
            Some(s) if s.state == St::Declined && auto => return Ok(None),
            Some(s) if s.state == St::Requested => {
                let id = s.request.clone().unwrap_or_default();
                match self.deps.secrets.folder_request(&svc.project, env, &id).await {
                    Ok(RequestState::Applied) => {
                        let (sid, e) = (svc.id.clone(), env.to_string());
                        self.db(move |s| s.move_applied(&sid, &e)).await?;
                        self.settings_changed();
                        log.line(format!("variables: roll secrets' change request {id} was applied; {} are read from {folder} now", s.names.join(", ")));
                        return Ok(Some(json!({ "state": "moved", "folder": folder, "request": id, "moved": s.names })));
                    }
                    Ok(RequestState::Open) => {
                        let message = format!("the variables stay in roll apps until roll secrets' change request {id} (moving them into {folder}) is applied");
                        return Ok(Some(json!({ "state": "requested", "folder": folder, "request": id, "message": message })));
                    }
                    Ok(RequestState::Ended) => {
                        let (sid, e) = (svc.id.clone(), env.to_string());
                        self.db(move |s| s.decline_move(&sid, &e)).await?;
                        let message = format!("roll secrets' change request {id} ended without being applied: the variables stay in roll apps (POST …/variables/move asks again)");
                        log.line(format!("variables: {message}"));
                        if auto {
                            return Ok(Some(json!({ "state": "declined", "folder": folder, "request": id, "message": message })));
                        }
                    }
                    Err(e) => return Ok(Some(json!({ "state": "requested", "folder": folder, "request": id, "message": format!("roll secrets' change request {id} couldn't be read: {e:#}") }))),
                }
            }
            _ => {}
        }
        // Refused this caller before, with the variables as they are: a deploy doesn't ask again
        // (an audit row and a log line each time); asking for it does, and clears every refusal.
        let (sid, e, c) = (svc.id.clone(), env.to_string(), caller.clone());
        if auto && self.db(move |s| s.refused_move(&sid, &e, &c)).await? {
            return Ok(None);
        }
        if !auto {
            let (sid, e) = (svc.id.clone(), env.to_string());
            self.db(move |s| s.clear_move_refusals(&sid, &e)).await?;
        }
        if !self.deps.secrets.folder_available(&svc.project, env, &svc.id).await {
            return if auto { Ok(None) } else { Err(Error::Conflict(format!("roll secrets doesn't hold {env} for {} here, so its variables stay in roll apps", svc.name))) };
        }
        let (sid, e) = (svc.id.clone(), env.to_string());
        let (own, sealed, files, runtime) = self.db(move |s| Ok((s.variables(&sid, &e)?, s.sealed_variables(&sid, &e)?, s.variable_files(&sid, &e)?, s.runtime_only(&sid, &e)?))).await?;
        let mut kept = Vec::new();
        let mut set = Vec::new();
        for (name, value) in own {
            let why = if value.contains("${{") {
                Some("a reference variable: roll apps fills it in at each deploy".to_string())
            } else if crate::model::secret_ref_env(&value).is_some() {
                Some("a roll:// reference: it reads roll secrets already".to_string())
            } else if files.contains_key(&name) {
                Some("kept as a file in its instances".to_string())
            } else if runtime.contains(&name) {
                Some("kept from builds (runtime only)".to_string())
            } else {
                None
            };
            match why {
                Some(why) => kept.push(json!({ "name": name, "why": why })),
                None => set.push(integrations::FolderVar { sensitive: sealed.contains(&name), name, value, link: None }),
            }
        }
        let names: Vec<String> = set.iter().map(|v| v.name.clone()).collect();
        // Its links' keys go in the same change (docs/apps/links-in-secrets.md); unlisted or
        // refused, they stay roll apps' and the variables move all the same.
        let plans = self.link_plan(&svc, &row, None, auto.then_some(caller.as_str())).await.unwrap_or_else(|e| {
            log.line(format!("links: they stay roll apps' for now: {e}"));
            Vec::new()
        });
        let mut link_names: Vec<String> = plans.iter().flat_map(|p| p.write.iter().map(|v| v.name.clone())).collect();
        let by_name = by.clone().unwrap_or_else(|| "operator".to_string());
        let message = format!("{}'s variables, moved in from roll apps", svc.name);
        let mut wrote = if set.is_empty() && plans.is_empty() {
            Ok(FolderWrite::Applied { seq: 0 })
        } else {
            let with_links: Vec<integrations::FolderVar> = set.iter().cloned().chain(plans.iter().flat_map(|p| p.write.clone())).collect();
            let stale: Vec<String> = plans.iter().flat_map(|p| p.stale.clone()).collect();
            self.deps.secrets.write_folder(who, &svc.project, env, &svc.id, with_links, stale, true, &message).await
        };
        // A move whose session roll secrets asks to confirm it's them isn't refused: nothing is
        // recorded, and it runs again at their next deploy or move. A person's own is asked the
        // same; a deploy's waits (the deploy isn't held for it).
        if let Err(e) = &wrote
            && let Some(why) = integrations::StepUp::of(e)
        {
            if !auto {
                return Err(Error::StepUpRequired(why));
            }
            log.line(format!("variables: they stay in roll apps for now: moving them into {folder} waits for a deploy from a session that confirmed it's you"));
            return Ok(None);
        }
        // Refused with its links (the caller may not link a resource, one isn't on the project's
        // canvas…): the variables again without them, and the links stay roll apps', said why.
        let links_refused = match &wrote {
            Ok(w) if !plans.is_empty() => {
                self.record_links(&svc, env, &plans, Ok(w)).await?;
                None
            }
            Err(e) if !plans.is_empty() => Some(format!("{e:#}")),
            _ => None,
        };
        if let Some(why) = &links_refused {
            self.record_links(&svc, env, &plans, Err(caller.as_str())).await?;
            log.line(format!("links: they stay roll apps': roll secrets refused putting them in {folder} ({why})"));
            link_names.clear();
            wrote = if set.is_empty() { Ok(FolderWrite::Applied { seq: 0 }) } else { self.deps.secrets.write_folder(who, &svc.project, env, &svc.id, set, Vec::new(), false, &message).await };
        }
        let mut answer = match wrote {
            Ok(FolderWrite::Applied { seq }) => {
                let (sid, e, n, b) = (svc.id.clone(), env.to_string(), names.clone(), by_name.clone());
                let entry = Audit::service("variables.moved", service, env, by.clone(), json!({ "folder": folder, "names": names, "links": link_names, "seq": seq }));
                self.audited([entry], move |s| s.start_move(&sid, &e, &n, (seq > 0).then_some(seq), None, &b)).await?;
                log.line(format!("variables: {} moved into roll secrets' {folder}; roll apps keeps its copies until a deploy resolves from there", if names.is_empty() { "none to move, so new ones go".to_string() } else { names.join(", ") }));
                if !link_names.is_empty() {
                    log.line(format!("links: {} are roll secrets' links in {folder} now", link_names.join(", ")));
                }
                json!({ "state": "moved", "folder": folder, "moved": names, "links": link_names, "kept": kept, "seq": seq })
            }
            Ok(FolderWrite::Requested { id }) => {
                let (sid, e, n, b, r) = (svc.id.clone(), env.to_string(), names.clone(), by_name.clone(), id.clone());
                let entry = Audit::service("variables.move_requested", service, env, by.clone(), json!({ "folder": folder, "names": names, "links": link_names, "request": id }));
                self.audited([entry], move |s| s.start_move(&sid, &e, &n, None, Some(&r), &b)).await?;
                let message = format!("{env} needs approval for changes to {folder}: roll secrets' change request {id} is open, and the variables stay in roll apps until it's applied");
                log.line(format!("variables: {message}"));
                json!({ "state": "requested", "folder": folder, "request": id, "moved": names, "links": link_names, "kept": kept, "message": message })
            }
            Err(e) => {
                let why = format!("{e:#}");
                let (sid, e) = (svc.id.clone(), env.to_string());
                let entry = Audit::service("variables.move_refused", service, env, by.clone(), json!({ "folder": folder, "why": why }));
                self.audited([entry], move |s| s.refuse_move(&sid, &e, &caller)).await?;
                let message = format!("the variables stay in roll apps, untouched: roll secrets refused moving them into {folder} ({why})");
                log.line(format!("variables: {message}"));
                if !auto {
                    return Err(Error::Forbidden(message));
                }
                json!({ "state": "apps", "folder": folder, "refused": why, "message": message })
            }
        };
        if let Some(why) = links_refused {
            answer["links_refused"] = json!(why);
        }
        self.settings_changed();
        Ok(Some(answer))
    }

    /// Whether a request whose grants `allows` answers for (as rolld's gate asks them) may act on
    /// `service` in `env` (a second action or environment inside one request): deploying there
    /// binds a `roll://` reference it writes as the service's runtime read; revealing there lets a
    /// promote copy `env`'s image elsewhere.
    pub async fn allowed_on(self: &Arc<Self>, service: &str, env: &str, allows: impl Fn(&roll_auth::scope::Resource) -> bool) -> Result<bool> {
        let (svc, row) = self.service_env(service, env).await?;
        Ok(allows(&gate_resource(&svc.project, Some(service), env, row.ephemeral, self.env_protected(service, env))))
    }

    /// `who`: whoever writes them, and whether they may deploy the service in `env` (`deploys`).
    /// Each `roll://` reference is bound to them (roll secrets' maker references); none, as an
    /// internal write, refuses one.
    pub async fn change_variables(self: &Arc<Self>, service: &str, env: &str, body: Value, who: Option<crate::integrations::Asker<'_>>, deploys: bool) -> Result<Value> {
        let (svc_row, _) = self.service_env(service, env).await?;
        let (sid, e) = (service.to_string(), env.to_string());
        let in_folder = self.db(move |s| s.env_store(&sid, &e)).await?.is_some_and(|s| matches!(s.state, crate::store::EnvStoreState::Moved | crate::store::EnvStoreState::Folder));
        let mut makers: BTreeMap<String, String> = BTreeMap::new();
        let o = body.as_object().ok_or_else(|| Error::BadRequest("the body is {set?, unset?}".into()))?;
        let mut set = BTreeMap::new();
        if let Some(s) = o.get("set") {
            for (k, v) in s.as_object().ok_or_else(|| Error::BadRequest("set is an object of names to values".into()))? {
                check_var_name(k)?;
                let v = v.as_str().ok_or_else(|| Error::BadRequest(format!("{k}'s value is a string")))?;
                if v.len() > 64 << 10 || v.contains('\0') {
                    return Err(Error::BadRequest(format!("{k}'s value is at most 64 KiB, without NUL")));
                }
                // A roll secrets reference is bound to whoever sets it (roll secrets' maker
                // references): refused unless they may reveal it now, read as them at each deploy.
                // Its own environment's, set by someone who may deploy there, is a runtime read
                // (`bind_ref_runtime`: sensitive keys too, while they may still reveal it); any
                // other only as they may read it (`bind_ref`). Never as the service's runtime alone:
                // a writer would read every folder of the environment through it.
                match crate::model::secret_ref_env(v) {
                    Some(Ok(_)) if !crate::model::secret_ref_folder_ok(v, service) => {
                        return Err(Error::BadRequest(format!("{k}: {v} is another service's folder (/services/<id> is each service's own)")));
                    }
                    Some(Ok(e)) => {
                        let Some(who) = who else {
                            return Err(Error::BadRequest(format!("{k}: {v} is the {e} environment's secret: set it through the API, as a person who may reveal it")));
                        };
                        let bound = match e == env && deploys {
                            true => self.deps.secrets.bind_ref_runtime(who, &svc_row.project, service, v, env).await,
                            false => self.deps.secrets.bind_ref(who, &svc_row.project, service, v).await,
                        };
                        makers.insert(k.clone(), bound.map_err(|why| integrations::StepUp::or(why, |why| Error::Forbidden(format!("{k}: {v}: {why:#}"))))?);
                    }
                    Some(Err(e)) => return Err(Error::BadRequest(format!("{k}: {e}"))),
                    _ => {}
                }
                set.insert(k.clone(), v.to_string());
            }
        }
        let mut unset = Vec::new();
        if let Some(u) = o.get("unset") {
            for n in u.as_array().ok_or_else(|| Error::BadRequest("unset is a list of names".into()))? {
                unset.push(n.as_str().ok_or_else(|| Error::BadRequest("unset is a list of names".into()))?.to_string());
            }
        }
        // Seal: set and run with, never shown again (Railway's sealed variables).
        let mut seal = BTreeSet::new();
        if let Some(n) = o.get("seal") {
            for n in n.as_array().ok_or_else(|| Error::BadRequest("seal is a list of names".into()))? {
                seal.insert(n.as_str().ok_or_else(|| Error::BadRequest("seal is a list of names".into()))?.to_string());
            }
        }
        // Kept as files (Render's secret files): a name to an absolute path, or null for the
        // environment again.
        let mut files: Vec<(String, Option<String>)> = Vec::new();
        if let Some(f) = o.get("files") {
            for (k, p) in f.as_object().ok_or_else(|| Error::BadRequest("files is an object of names to paths (or null)".into()))? {
                files.push((k.clone(), match p {
                    Value::Null => None,
                    Value::String(p) => Some(check_file_path(p)?),
                    _ => return Err(Error::BadRequest(format!("files.{k} is an absolute path, or null"))),
                }));
            }
        }
        // Only for its instances (Vercel's and Netlify's runtime scope): never a build's steps,
        // so a dependency's install script can't read it.
        let mut runtime: Vec<(String, bool)> = Vec::new();
        if let Some(r) = o.get("runtime_only") {
            for (k, on) in r.as_object().ok_or_else(|| Error::BadRequest("runtime_only is an object of names to true or false".into()))? {
                runtime.push((k.clone(), on.as_bool().ok_or_else(|| Error::BadRequest(format!("runtime_only.{k} is true or false")))?));
            }
        }
        if set.len() + unset.len() + seal.len() + files.len() + runtime.len() > 500 {
            return Err(Error::BadRequest("at most 500 variables at once".into()));
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let (have, mut kept) = self.db(move |s| Ok((s.variables(&sid, &e)?, s.variable_files(&sid, &e)?))).await?;
        if let Some(n) = seal.iter().find(|n| unset.contains(n) || !(set.contains_key(*n) || have.contains_key(*n))) {
            return Err(Error::BadRequest(format!("{n} isn't one of the environment's own variables to seal")));
        }
        if let Some((n, _)) = runtime.iter().find(|(n, on)| *on && (unset.contains(n) || !(set.contains_key(n) || have.contains_key(n)))) {
            return Err(Error::BadRequest(format!("{n} isn't one of the environment's own variables to keep from builds")));
        }
        if let Some((n, _)) = files.iter().find(|(n, p)| p.is_some() && (unset.contains(n) || !(set.contains_key(n) || have.contains_key(n)))) {
            return Err(Error::BadRequest(format!("{n} isn't one of the environment's own variables to keep as a file")));
        }
        for (n, p) in &files {
            match p {
                Some(p) => kept.insert(n.clone(), p.clone()),
                None => kept.remove(n),
            };
        }
        for n in &unset {
            kept.remove(n);
        }
        if kept.len() > MAX_FILES {
            return Err(Error::BadRequest(format!("at most {MAX_FILES} variables as files")));
        }
        let mut paths: Vec<&String> = kept.values().collect();
        paths.sort();
        if paths.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::BadRequest("two variables can't be the same file".into()));
        }
        // Moved into roll secrets: a plain variable goes to the service's folder (a new one, or
        // one only the folder has), written as whoever sets it; an unset there deletes it. What
        // stays roll apps' own (references, files, runtime-only ones, those it still holds) stays.
        let mut request = None;
        if in_folder {
            let runtime_on: BTreeSet<&String> = runtime.iter().filter(|(_, on)| *on).map(|(n, _)| n).collect();
            let to_folder: Vec<String> = set.iter().filter(|(k, v)| !have.contains_key(*k) && !v.contains("${{") && crate::model::secret_ref_env(v).is_none() && !kept.contains_key(*k) && !runtime_on.contains(k)).map(|(k, _)| k.clone()).collect();
            let unset_folder: Vec<String> = unset.iter().filter(|n| !have.contains_key(*n) && !set.contains_key(*n)).cloned().collect();
            if !to_folder.is_empty() || !unset_folder.is_empty() {
                let folder = crate::model::service_folder(service);
                let Some(who) = who else {
                    return Err(Error::BadRequest(format!("{env}'s variables live in roll secrets' {folder}: set them as a person or token who may write there")));
                };
                let vars = to_folder.iter().map(|k| integrations::FolderVar { name: k.clone(), value: set[k].clone(), sensitive: seal.contains(k), link: None }).collect();
                match self.deps.secrets.write_folder(who, &svc_row.project, env, service, vars, unset_folder.clone(), false, &format!("{}'s variables, set through roll apps", svc_row.name)).await {
                    Ok(integrations::FolderWrite::Applied { .. }) => {}
                    Ok(integrations::FolderWrite::Requested { id }) => request = Some(id),
                    Err(e) => return Err(integrations::StepUp::or(e, |e| Error::Forbidden(format!("{folder} in roll secrets: {e:#}")))),
                }
                for k in &to_folder {
                    set.remove(k);
                    seal.remove(k);
                }
                unset.retain(|n| !unset_folder.contains(n));
            }
        }
        let (sid, e, gone) = (service.to_string(), env.to_string(), unset.clone());
        self.db(move |s| s.change_variables_made(&sid, &e, &set, &unset, &seal, &makers)).await?;
        // Unset ones' files and scopes go with them.
        for (n, on) in runtime.into_iter().chain(gone.iter().map(|n| (n.clone(), false))) {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_runtime_only(&sid, &e, &n, on)).await?;
        }
        for (n, p) in files.into_iter().chain(gone.into_iter().map(|n| (n, None))) {
            let (sid, e) = (service.to_string(), env.to_string());
            self.db(move |s| s.set_variable_file(&sid, &e, &n, p.as_deref())).await?;
        }
        let mut v = self.variables(service, env, None).await?;
        if let Some(id) = request {
            v["request"] = json!(id);
        }
        Ok(v)
    }

    async fn service_env(self: &Arc<Self>, service: &str, env: &str) -> Result<(ServiceRow, EnvRow)> {
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await
    }

    // ── links ──

    pub async fn links(self: &Arc<Self>, service: &str) -> Result<Vec<Link>> {
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let sid = service.to_string();
        let (rows, options, pending, handed) = self.db(move |s| Ok((s.links_minted(&sid)?, s.link_options(&sid)?, s.revocations_pending(&sid)?, s.links_handed_over(&sid)?))).await?;
        let mut out = Vec::new();
        for (kind, r, prefix, minted) in rows {
            // A managed link's keys in roll secrets rotate there, once its shared one went.
            let handed_over = handed.contains(&(kind, r.clone()));
            let rotates = (minted.is_some() || handed_over) && kind != LinkKind::Service;
            let names = self.link_listed(&svc, kind, &r, minted, handed_over).await;
            let vars = names
                .map(|mut v| {
                    integrations::pg_parts(kind, &mut v);
                    v.into_iter().map(|(k, _)| format!("{prefix}{k}")).collect()
                })
                .unwrap_or_default();
            let opts: integrations::LinkOptions = options.get(&(kind.as_str().to_string(), r.clone())).and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
            let revoking = pending.get(&(kind.as_str().to_string(), r.clone())).copied();
            out.push(Link { kind, r#ref: r, prefix, vars, indices: None, access: None, rotates, revoking }.narrowed(&opts));
        }
        Ok(out)
    }

    pub async fn put_link(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, body: Value, audit: Option<Audit>) -> Result<Link> {
        // Its entry goes with the first write: a new credential swapped in, or the link itself.
        let p = Arc::new(audit::Pending::new(audit.into_iter().collect()));
        self.audit_scope(p, self.put_link_in(service, kind, r#ref, body)).await
    }

    async fn put_link_in(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, body: Value) -> Result<Link> {
        let kind = LinkKind::parse(kind)?;
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        // A service's URLs are named for it unless asked otherwise (`API_URL`): a bare `URL`
        // says nothing.
        let named = || {
            let rr = r#ref.to_string();
            async move {
                let missing = format!("no service {rr} in this project");
                let target = self.db(move |s| s.service(&rr)).await.map_err(|_| Error::BadRequest(missing))?;
                let mut p: String = target.name.to_ascii_uppercase().replace('-', "_");
                if p.starts_with(|c: char| c.is_ascii_digit()) {
                    p.insert_str(0, "SERVICE_");
                }
                Ok::<String, Error>(format!("{p}_"))
            }
        };
        // A database made from a template gives `DATABASE_URL`, as a database's link does.
        let database = kind == LinkKind::Service && {
            let rr = r#ref.to_string();
            self.db(move |s| s.service(&rr)).await.is_ok_and(|t| t.template.is_some())
        };
        let prefix = match body.get("prefix") {
            None | Some(Value::Null) if kind == LinkKind::Service && !database => named().await?,
            Some(Value::String(p)) if p.is_empty() && kind == LinkKind::Service && !database => named().await?,
            None | Some(Value::Null) => String::new(),
            Some(Value::String(p)) if p.is_empty() => String::new(),
            Some(Value::String(p)) => {
                check_var_name(p)?;
                if p.ends_with('_') { p.clone() } else { format!("{p}_") }
            }
            Some(_) => return Err(Error::BadRequest("prefix is a variable name prefix".into())),
        };
        // A search link narrowed: its key for some indices only, and read or append only.
        let options = link_options(kind, &body)?;
        let opts_text = Value::Object(options.clone()).to_string();
        // Credentials the link makes for itself, once: a link that's there already keeps its own
        // (setting its prefix again never makes another), unless it's narrowed otherwise now:
        // then a new key with the new options replaces it, and the old one is revoked.
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let (had, had_opts, in_folders) = self
            .db(move |s| {
                let m = s.links_minted(&sid)?.into_iter().find(|(k, rr, _, _)| *k == kind && *rr == r).and_then(|(_, _, _, m)| m);
                let o = s.link_options(&sid)?.remove(&(kind.as_str().to_string(), r.clone()));
                Ok((m, o, s.link_keys_anywhere(&sid, kind, &r)? || s.links_handed_over(&sid)?.contains(&(kind, r))))
            })
            .await?;
        // Its keys in roll secrets carry the options they were issued with, and nothing reissues
        // them: narrowing it here would answer what didn't happen.
        if in_folders && had_opts.as_deref().is_some_and(|o| o != opts_text) {
            return Err(Error::Conflict(format!("{} {ref}'s keys are in the service's roll secrets folders, issued with its current indices and access: to change them, unlink it and link it again", kind.as_str())));
        }
        if let Some(old) = had.as_ref().filter(|_| had_opts.as_deref().unwrap_or("{}") != opts_text) {
            let new = self.deps.resources.link(kind, r#ref, service, &options).await.map_err(|e| Error::BadRequest(e.to_string()))?.ok_or_else(|| Error::BadRequest(format!("{} made no credential for the link", kind.as_str())))?;
            let (sid, r, was, n, o) = (service.to_string(), r#ref.to_string(), old.kept.clone(), new.clone(), opts_text.clone());
            match self.db(move |s| s.swap_link_minted(&sid, kind, &r, &was, &n, &o)).await {
                Ok(old) => self.revoke_owed(old).await,
                Err(e) => {
                    self.end_untaken(service, kind, r#ref, &new.kept).await;
                    return Err(e);
                }
            }
        }
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let (had, handed_over) = self.db(move |s| Ok((s.links_minted(&sid)?.into_iter().find(|(k, rr, _, _)| *k == kind && *rr == r).and_then(|(_, _, _, m)| m), s.links_handed_over(&sid)?.contains(&(kind, r))))).await?;
        // A managed link that handed its credential over to roll secrets makes none here: an
        // environment whose keys aren't in the folder gets one at its deploy ([`Apps::remint`]).
        let handed_over = had.is_none() && handed_over;
        let fresh = had.is_none() && !handed_over;
        let minted = match had {
            Some(m) => Some(m),
            None if handed_over => None,
            None => self.deps.resources.link(kind, r#ref, service, &options).await.map_err(|e| Error::BadRequest(e.to_string()))?,
        };
        let vars = self.link_listed(&svc, kind, r#ref, minted.clone(), handed_over).await.map_err(|e| Error::BadRequest(e.to_string()))?;
        // One name, one link (review 33, finding 5): where two gave it, the later by `kind, ref`
        // would win at a deploy, so a second is refused, naming both.
        // The other links it's checked against, which the write finds unchanged or refuses.
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let seen = self.db(move |s| Ok(s.links(&sid)?.into_iter().filter(|(k, rr, _)| !(*k == kind && *rr == r)).collect::<Vec<_>>())).await;
        let clash = match seen {
            Ok(seen) => match self.link_clash(service, kind, r#ref, &prefix, &vars).await {
                Ok(None) => Ok(seen),
                Ok(Some(why)) => Err(Error::Conflict(why)),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        let (sid, r, p, m, o) = (service.to_string(), r#ref.to_string(), prefix.clone(), minted.clone(), opts_text.clone());
        let kept = match clash {
            Ok(seen) => self.db(move |s| s.put_link(&sid, kind, &r, &p, m.as_ref(), &o, &seen)).await,
            Err(e) => Err(e),
        };
        let vars = match kept {
            Ok(true) => vars,
            // Another request made the link first, with credentials of its own: those stay,
            // and what this one made goes again.
            Ok(false) => {
                if let Some(m) = minted.as_ref().filter(|_| fresh) {
                    self.end_untaken(service, kind, r#ref, &m.kept).await;
                }
                let (sid, r) = (service.to_string(), r#ref.to_string());
                self.db(move |s| s.links_minted(&sid)).await?.into_iter().find(|(k, rr, _, _)| *k == kind && *rr == r).and_then(|(_, _, _, m)| m).map_or(vars, |m| m.vars)
            }
            Err(e) => {
                // Not kept: what was just made for it goes again.
                if let Some(m) = minted.as_ref().filter(|_| fresh) {
                    self.end_untaken(service, kind, r#ref, &m.kept).await;
                }
                return Err(e);
            }
        };
        let mut vars = vars;
        integrations::pg_parts(kind, &mut vars);
        let rotates = (minted.is_some() || handed_over) && kind != LinkKind::Service;
        Ok(Link { kind, r#ref: r#ref.to_string(), vars: vars.into_iter().map(|(k, _)| format!("{prefix}{k}")).collect(), prefix, indices: None, access: None, rotates, revoking: None }.narrowed(&options))
    }

    /// The first variable another link of the service gives already among those this one would
    /// (`prefix` + `vars`' names), said with both links: `None` when there's none.
    async fn link_clash(self: &Arc<Self>, service: &str, kind: LinkKind, r#ref: &str, prefix: &str, vars: &[(String, String)]) -> Result<Option<String>> {
        let mut mine = vars.to_vec();
        integrations::pg_parts(kind, &mut mine);
        let mine: Vec<String> = mine.into_iter().map(|(k, _)| format!("{prefix}{k}")).collect();
        for other in self.links(service).await? {
            if other.kind == kind && other.r#ref == r#ref {
                continue;
            }
            if let Some(name) = mine.iter().find(|n| other.vars.contains(n)) {
                return Ok(Some(format!("{name} comes from {} {} already, and {} {ref} would give it too: give this link a prefix", other.kind.as_str(), other.r#ref, kind.as_str(), ref = r#ref)));
            }
        }
        Ok(None)
    }

    /// What a link sets, as production gets it, for its listing: a managed link whose credential
    /// went to roll secrets by its provider's names (nothing is made for a listing).
    async fn link_listed(self: &Arc<Self>, svc: &ServiceRow, kind: LinkKind, r#ref: &str, minted: Option<integrations::Minted>, handed_over: bool) -> anyhow::Result<Vec<(String, String)>> {
        match minted {
            None if handed_over => Ok(self.deps.resources.link_fields(kind, r#ref).await?.into_iter().map(|f| (f.name, String::new())).collect()),
            m => self.link_values(svc, kind, r#ref, "production", m).await,
        }
    }

    /// The variables a link gives, by name, for one that can't be read now. Empty: not known.
    async fn link_names(&self, kind: LinkKind, r#ref: &str, prefix: &str) -> Vec<String> {
        let names = match kind {
            LinkKind::Postgres => vec!["DATABASE_URL".to_string()],
            LinkKind::Redis => vec!["REDIS_URL".to_string()],
            LinkKind::Service => Vec::new(),
            _ => self.deps.resources.link_fields(kind, r#ref).await.map(|f| f.into_iter().map(|f| f.name).collect()).unwrap_or_default(),
        };
        names.into_iter().map(|n| format!("{prefix}{n}")).collect()
    }

    /// A link as a person knows it: another service by its name while it's (or was) one of this
    /// project's, a resource by its kind and ref.
    async fn link_label(self: &Arc<Self>, service: &ServiceRow, kind: LinkKind, r#ref: &str) -> String {
        if kind == LinkKind::Service {
            let rr = r#ref.to_string();
            if let Ok((s, deleted)) = self.db(move |s| s.service_any(&rr)).await
                && s.project == service.project
            {
                return format!("{}{}", s.name, if deleted.is_some() { " (deleted)" } else { "" });
            }
        }
        format!("{} {ref}", kind.as_str())
    }

    /// A link's variables now, as `service` gets them in `env`: another service's URLs (apps'
    /// own), else the resource's through [`crate::integrations::Resources`].
    /// What a link sets now: the resource's variables read again (an endpoint, a login that was
    /// rotated), with the credentials the link made for itself over them. A minted link whose
    /// resource can't be read now keeps what it made.
    async fn link_values(self: &Arc<Self>, service: &ServiceRow, kind: LinkKind, r#ref: &str, env: &str, minted: Option<integrations::Minted>) -> anyhow::Result<Vec<(String, String)>> {
        self.link_read(service, kind, r#ref, env, minted).await.map(|(vars, _)| vars)
    }

    /// [`Self::link_values`], with why the resource couldn't be read when only the link's own
    /// credentials are there: half a link, which a deploy never puts live.
    async fn link_read(self: &Arc<Self>, service: &ServiceRow, kind: LinkKind, r#ref: &str, env: &str, minted: Option<integrations::Minted>) -> anyhow::Result<(Vec<(String, String)>, Option<anyhow::Error>)> {
        let Some(m) = minted else { return Ok((self.link_vars(service, kind, r#ref, env).await?, None)) };
        let read = match kind {
            LinkKind::Service => self.link_vars(service, kind, r#ref, env).await,
            // A tasks link's keys are only read with its own: without them it fails, never half
            // of it (a URL and a token, no keys to check deliveries).
            LinkKind::Tasks => Ok(self.deps.resources.link_vars_as(kind, r#ref, &m.vars).await?),
            _ => self.deps.resources.link_vars_as(kind, r#ref, &m.vars).await,
        };
        let (mut out, short) = match read {
            Ok(vars) => (vars, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        for (k, v) in m.vars {
            match out.iter_mut().find(|(have, _)| *have == k) {
                Some(slot) => slot.1 = v,
                None => out.push((k, v)),
            }
        }
        Ok((out, short))
    }

    async fn link_vars(self: &Arc<Self>, service: &ServiceRow, kind: LinkKind, r#ref: &str, env: &str) -> anyhow::Result<Vec<(String, String)>> {
        if kind != LinkKind::Service {
            return self.deps.resources.link_vars(kind, r#ref).await;
        }
        let (rr, e) = (r#ref.to_string(), env.to_string());
        let (target, row) = self.db(move |s| Ok((s.service(&rr)?, s.environment(&rr, &e).ok()))).await.map_err(|_| anyhow::anyhow!("no service {ref} in this project"))?;
        // Checked at each read: a service moved to another project stops being reachable.
        anyhow::ensure!(target.project == service.project && target.id != service.id, "no service {ref} in this project");
        anyhow::ensure!(target.run.kind == RunType::Web, "{} isn't a web service: only a web service has URLs", target.name);
        // A database or broker made from a template (MySQL, MongoDB, RabbitMQ): its credentials in this environment, read now,
        // as its own deploy reads them (from its folder once they moved).
        if let Some(t) = target.template.as_deref().and_then(|t| template::Template::parse(t).ok()) {
            anyhow::ensure!(row.is_some(), "{} has no {env} environment", target.name);
            let (own, ..) = self.own_values(&target, row.as_ref()).await?;
            let port = target.run.port.unwrap_or(t.port());
            return t.link_vars(&format!("{}.{env}.internal", target.name), port, &own).map_err(|e| anyhow::anyhow!("{}: {e}", target.name));
        }
        // The port its live deployment listens on (a Dockerfile's EXPOSE, an environment's own).
        let active = row.as_ref().and_then(|r| r.active.clone());
        let port = match active {
            Some(a) => self.db(move |s| s.deployment(&a)).await.ok().and_then(|d| d.run.port),
            None => None,
        };
        let port = port.or(target.run.port).unwrap_or(8080);
        let mut v = vec![("URL".to_string(), format!("http://{}.{env}.internal:{port}", target.name))];
        if let Some(row) = row.filter(|_| target.run.public) {
            v.push(("PUBLIC_URL".to_string(), self.url(&row.slug)));
        }
        Ok(v)
    }

    /// A managed link's own credential made again, for an environment whose keys aren't in the
    /// service's folder after its shared one went to roll secrets ([`Apps::retire_shared`]); it
    /// goes the same way once that environment's keys are there. Only for a deploy (`mint`): a
    /// listing makes nothing. Another request's, if it came first.
    async fn remint(self: &Arc<Self>, svc: &ServiceRow, kind: LinkKind, r#ref: &str, mint: bool) -> anyhow::Result<Option<integrations::Minted>> {
        if !mint {
            return Ok(None);
        }
        let sid = svc.id.clone();
        let options: integrations::LinkOptions = self.db(move |s| s.link_options(&sid)).await?.remove(&(kind.as_str().to_string(), r#ref.to_string())).and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
        let Some(m) = self.deps.resources.link(kind, r#ref, &svc.id, &options).await? else { return Ok(None) };
        let (sid, r, mm) = (svc.id.clone(), r#ref.to_string(), m.clone());
        match self.db(move |s| s.remint_link(&sid, kind, &r, &mm)).await {
            Ok(true) => return Ok(Some(m)),
            // Not kept, nor another's: what was just made goes again.
            Err(e) => {
                self.end_untaken(&svc.id, kind, r#ref, &m.kept).await;
                return Err(e.into());
            }
            Ok(false) => self.end_untaken(&svc.id, kind, r#ref, &m.kept).await,
        }
        let (sid, r) = (svc.id.clone(), r#ref.to_string());
        Ok(self.db(move |s| s.links_minted(&sid)).await?.into_iter().find(|(k, rr, _, _)| *k == kind && *rr == r).and_then(|(_, _, _, m)| m))
    }

    pub async fn delete_link(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, audit: Audit) -> Result<()> {
        let kind = LinkKind::parse(kind)?;
        let (sid, r) = (service.to_string(), r#ref.to_string());
        let owed = self.audited([audit], move |s| s.delete_link(&sid, kind, &r)).await?;
        // Each environment's branch of it goes too.
        let sid = service.to_string();
        for e in self.db(move |s| s.environments(&sid)).await.unwrap_or_default() {
            self.drop_branches(service, &e.name, Some((kind, r#ref.to_string()))).await;
        }
        if let Some(owed) = owed {
            self.revoke_owed(owed).await;
        }
        Ok(())
    }

    /// What `svc`'s links put in `env`'s own folder now (docs/apps/links-in-secrets.md), one
    /// [`LinkPlan`] each, never inherited by an environment based on `env` (a preview):
    /// Postgres's `DATABASE_URL` and Redis's URLs, each roll secrets' live link to the resource's
    /// field; a bucket's, a stream's, a queue's or a search cluster's keys as its roll secrets
    /// provider suggests them, the credential `managed` (issued for this environment's keys, with
    /// the link's options and the longest grace) and the rest live. None in a preview's
    /// environment or one with data of its own (their branches come through roll apps), none for
    /// a tasks link (roll secrets has no provider for it), and no key for a name roll secrets holds
    /// for the service already (it wins over the link, as it did). A link waiting on a change request is
    /// left alone (a deploy doesn't open another), and so is one roll secrets refused `refused_by`
    /// (a deploy's caller) or whose request ended unapplied; None: asked for, so asked again.
    async fn link_plan(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, only: Option<(LinkKind, &str)>, refused_by: Option<&str>) -> Result<Vec<LinkPlan>> {
        use integrations::RequestState;
        if env.ephemeral {
            return Ok(Vec::new());
        }
        let (sid, e) = (svc.id.clone(), env.name.clone());
        let (links, own_data, mut wrote, options) = self.db(move |s| Ok((s.links_minted(&sid)?, s.env_data(&sid, &e)?, s.link_keys(&sid, &e)?, s.link_options(&sid)?))).await?;
        let moves = |k: &LinkKind, m: &Option<integrations::Minted>| match k {
            LinkKind::Postgres | LinkKind::Redis => m.is_none(),
            k => k.issued_in_secrets(),
        };
        let links: Vec<_> = links.into_iter().filter(|(k, r, _, m)| moves(k, m) && only.is_none_or(|(ok, or)| ok == *k && or == r)).collect();
        if own_data || links.is_empty() {
            return Ok(Vec::new());
        }
        let listed = self.deps.secrets.service_keys(&svc.project, &env.name, &svc.id).await.map_err(|e| Error::Internal(format!("roll secrets' keys for {} couldn't be listed: {e:#}", env.name)))?;
        let mut out = Vec::new();
        for (kind, r, prefix, _) in links {
            let before = wrote.remove(&(kind, r.clone())).unwrap_or_default();
            let mut rec = before.clone();
            if let Some(id) = rec.request.clone() {
                match self.deps.secrets.folder_request(&svc.project, &env.name, &id).await {
                    Ok(RequestState::Open) | Err(_) => continue,
                    Ok(RequestState::Applied) => rec.request = None,
                    // Ended unapplied: a deploy doesn't ask again; linking or a move asked for does.
                    Ok(RequestState::Ended) => {
                        rec.request = None;
                        rec.refused = Some(ANYONE.into());
                    }
                }
            }
            // What it wrote that's still there: the rest was never applied, or someone deleted it.
            rec.names.retain(|n| listed.iter().any(|k| k.name == *n && k.link_key_of(kind, &r)));
            if rec != before {
                let (sid, e, rr, rc) = (svc.id.clone(), env.name.clone(), r.clone(), rec.clone());
                self.db(move |s| s.put_link_keys(&sid, &e, kind, &rr, &rc)).await?;
            }
            if refused_by.is_some() && rec.refused.as_deref().is_some_and(|w| w == ANYONE || Some(w) == refused_by) {
                continue;
            }
            // Redis's REST pair only where the database has one (as the link gives it).
            let fields: Vec<integrations::LinkField> = match kind {
                LinkKind::Redis => self.link_vars(svc, kind, &r, &env.name).await.map(|v| v.into_iter().map(|(k, _)| k).collect()).unwrap_or_else(|_| vec!["REDIS_URL".into()]),
                LinkKind::Postgres => vec!["DATABASE_URL".into()],
                _ => Vec::new(),
            }
            .into_iter()
            .filter_map(|name: String| Some(integrations::LinkField { field: link_field(kind, &name)?.into(), name, managed: false }))
            .collect();
            // A managed kind's, as its provider suggests them; not listed (the resource gone, or
            // not answering), the link stays roll apps' here for now.
            let fields = match kind.issued_in_secrets() {
                false => fields,
                true => match self.deps.resources.link_fields(kind, &r).await {
                    Ok(f) if f.iter().any(|f| f.managed) => f,
                    Ok(_) => continue,
                    Err(e) => {
                        tracing::info!(service = %svc.id, kind = kind.as_str(), r#ref = %r, error = %e, "apps: a link's keys couldn't be listed, so it stays roll apps' for now");
                        continue;
                    }
                },
            };
            // A managed key's options: the link's own, and the longest grace roll secrets keeps a
            // rotated credential for, which roll apps ends sooner once nothing holds it.
            let mut managed_options: integrations::LinkOptions = options.get(&(kind.as_str().to_string(), r.clone())).and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
            managed_options.insert("grace_minutes".into(), json!(crate::rotate::GRACE_MINUTES));
            // One credential's keys are issued together (a key pair is one access key): a name of
            // it someone else holds keeps the link roll apps' here, and one of them missing writes
            // them all again.
            let credential: Vec<String> = fields.iter().filter(|f| f.managed).map(|f| format!("{prefix}{}", f.name)).collect();
            if credential.iter().any(|n| listed.iter().any(|k| k.name == *n && !k.link_key_of(kind, &r))) {
                continue;
            }
            let reissue = credential.iter().any(|n| !listed.iter().any(|k| k.name == *n));
            let mut plan = LinkPlan { kind, r#ref: r.clone(), names: Vec::new(), write: Vec::new(), stale: Vec::new(), rec };
            for f in fields {
                let name = format!("{prefix}{}", f.name);
                if !listed.iter().any(|k| k.name == name) || (f.managed && reissue) {
                    let options = if f.managed { managed_options.clone() } else { Default::default() };
                    plan.write.push(integrations::FolderVar { name: name.clone(), value: String::new(), sensitive: false, link: Some(integrations::FolderLink { kind, r#ref: r.clone(), field: f.field, managed: f.managed, options }) });
                }
                plan.names.push(name);
            }
            // Its keys under a prefix it no longer has: deleted in the same change.
            plan.stale = plan.rec.names.iter().filter(|n| !plan.names.contains(n)).cloned().collect();
            if !plan.write.is_empty() || !plan.stale.is_empty() {
                out.push(plan);
            }
        }
        Ok(out)
    }

    /// What a write of `plans` did, kept per link ([`crate::store::LinkKeys`]): the names written
    /// (or asked for), the request it waits on, or `caller` refused.
    async fn record_links(self: &Arc<Self>, svc: &ServiceRow, env: &str, plans: &[LinkPlan], wrote: std::result::Result<&integrations::FolderWrite, &str>) -> Result<()> {
        use integrations::FolderWrite;
        for p in plans {
            let mut rec = p.rec.clone();
            match wrote {
                Ok(w) => {
                    rec.refused = None;
                    rec.names.extend(p.write.iter().map(|v| v.name.clone()));
                    rec.request = match w {
                        FolderWrite::Applied { .. } => {
                            rec.names.retain(|n| !p.stale.contains(n));
                            None
                        }
                        FolderWrite::Requested { id } => Some(id.clone()),
                    };
                }
                Err(caller) => rec.refused = Some(caller.to_string()),
            }
            rec.names.sort();
            rec.names.dedup();
            let (sid, e, r) = (svc.id.clone(), env.to_string(), p.r#ref.clone());
            let kind = p.kind;
            self.db(move |s| s.put_link_keys(&sid, &e, kind, &r, &rec)).await?;
        }
        // A managed link's shared credential goes once every environment has its own.
        if matches!(wrote, Ok(FolderWrite::Applied { .. })) {
            for p in plans.iter().filter(|p| p.kind.issued_in_secrets()) {
                self.retire_shared(&svc.id, p.kind, &p.r#ref).await;
            }
        }
        Ok(())
    }

    /// `env`'s link keys ([`Apps::link_plan`]) written into the service's folder as `who`, one
    /// change, where its variables live there already ([`Apps::move_variables`] moves both
    /// together otherwise). None: nothing to write. Refused, the links stay roll apps' there
    /// (deploys resolve them as before), and the answer says why. `auto`: a deploy's, which doesn't
    /// ask again what roll secrets refused its caller or a request that ended unapplied.
    async fn move_links(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow, who: integrations::Asker<'_>, only: Option<(LinkKind, &str)>, by: Option<String>, auto: bool) -> Result<Option<Value>> {
        use integrations::FolderWrite;
        let log = self.logs.sink(format!("env:{}/{}", svc.id, env.name), crate::logs::Stream::System);
        let caller = caller_of(who);
        let plans = match self.link_plan(svc, env, only, auto.then_some(caller.as_str())).await {
            Ok(p) => p,
            Err(e) => {
                log.line(format!("links: they stay roll apps' for now: {e}"));
                return Ok(None);
            }
        };
        if plans.is_empty() {
            return Ok(None);
        }
        let set: Vec<integrations::FolderVar> = plans.iter().flat_map(|p| p.write.clone()).collect();
        let unset: Vec<String> = plans.iter().flat_map(|p| p.stale.clone()).collect();
        let names: Vec<String> = set.iter().map(|k| k.name.clone()).collect();
        let folder = crate::model::service_folder(&svc.id);
        let wrote = self.deps.secrets.write_folder(who, &svc.project, &env.name, &svc.id, set, unset.clone(), true, &format!("{}'s links, moved in from roll apps", svc.name)).await;
        // As a move of the variables (above): a person's is asked to confirm it's them, a deploy's
        // waits for one from a session that has, recording nothing.
        if let Err(e) = &wrote
            && let Some(why) = integrations::StepUp::of(e)
        {
            if !auto {
                return Err(Error::StepUpRequired(why));
            }
            log.line(format!("links: they stay roll apps' for now: moving them into {folder} waits for a deploy from a session that confirmed it's you"));
            return Ok(None);
        }
        let answer = match &wrote {
            Ok(w @ FolderWrite::Applied { seq }) => {
                let entry = Audit::service("variables.moved", &svc.id, &env.name, by, json!({ "folder": folder, "links": names, "unlinked": unset.len(), "seq": seq }));
                self.audit_change(entry, self.record_links(svc, &env.name, &plans, Ok(w))).await?;
                log.line(format!("links: {} are roll secrets' links in {folder} now", names.join(", ")));
                json!({ "state": "moved", "folder": folder, "links": names, "seq": seq })
            }
            Ok(w @ FolderWrite::Requested { id }) => {
                let entry = Audit::service("variables.move_requested", &svc.id, &env.name, by, json!({ "folder": folder, "links": names, "request": id }));
                self.audit_change(entry, self.record_links(svc, &env.name, &plans, Ok(w))).await?;
                log.line(format!("links: roll secrets' change request {id} would put {} in {folder}; roll apps resolves them until it's applied", names.join(", ")));
                json!({ "state": "requested", "folder": folder, "links": names, "request": id })
            }
            Err(e) => {
                let why = format!("{e:#}");
                let entry = Audit::service("variables.move_refused", &svc.id, &env.name, by, json!({ "folder": folder, "links": names, "why": why }));
                self.audit_change(entry, self.record_links(svc, &env.name, &plans, Err(caller.as_str()))).await?;
                log.line(format!("links: they stay roll apps': roll secrets refused putting them in {folder} ({why})"));
                json!({ "state": "apps", "folder": folder, "links": names, "refused": why })
            }
        };
        self.settings_changed();
        Ok(Some(answer))
    }

    /// A new or changed link's keys, in each environment whose variables live in the service's
    /// folder already, as `who` (`PUT …/links/{kind}/{ref}`; a prefix changed, its old names go in
    /// the same change). Where roll secrets refuses or asks for an approval, roll apps resolves the
    /// link there, as before; the environment's log says so.
    pub async fn link_into_folders(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, who: integrations::Asker<'_>, by: Option<String>) -> Result<()> {
        use crate::store::EnvStoreState as St;
        let kind = LinkKind::parse(kind)?;
        let sid = service.to_string();
        for env in self.db(move |s| s.environments(&sid)).await? {
            let (sid, e) = (service.to_string(), env.name.clone());
            if !self.db(move |s| s.env_store(&sid, &e)).await?.is_some_and(|s| matches!(s.state, St::Moved | St::Folder)) {
                continue;
            }
            let (svc, row) = self.service_env(service, &env.name).await?;
            self.move_links(&svc, &row, who, Some((kind, r#ref)), by.clone(), false).await?;
        }
        Ok(())
    }

    /// Before an unlink: the keys roll apps wrote for the link ([`crate::store::LinkKeys`]) deleted
    /// from every environment's folder as `who` (roll secrets revokes what it issued for them);
    /// never a key someone else put there. Refused anywhere, the unlink is refused (403); an
    /// approval asked for, or a change request of the link's keys still open, holds it too (409,
    /// naming the request): no folder keeps, or later gets, keys reading a resource the service no
    /// longer links.
    pub async fn unlink_from_folders(self: &Arc<Self>, service: &str, kind: &str, r#ref: &str, who: integrations::Asker<'_>, by: Option<String>) -> Result<()> {
        use integrations::{FolderWrite, RequestState};
        let kind = LinkKind::parse(kind)?;
        let sid = service.to_string();
        for env in self.db(move |s| s.environments(&sid)).await? {
            if env.ephemeral {
                continue;
            }
            let (svc, _) = self.service_env(service, &env.name).await?;
            let (sid, e) = (svc.id.clone(), env.name.clone());
            let Some(mut rec) = self.db(move |s| s.link_keys(&sid, &e)).await?.remove(&(kind, r#ref.to_string())) else { continue };
            let folder = crate::model::service_folder(&svc.id);
            if let Some(id) = rec.request.take() {
                match self.deps.secrets.folder_request(&svc.project, &env.name, &id).await {
                    Ok(RequestState::Applied | RequestState::Ended) => {}
                    Ok(RequestState::Open) | Err(_) => return Err(Error::Conflict(format!("{} {ref} stays linked: roll secrets' change request {id} for its keys in {}'s {folder} is open; once it's applied or closed, unlink again", kind.as_str(), env.name))),
                }
            }
            let listed = self.deps.secrets.service_keys(&svc.project, &env.name, &svc.id).await.map_err(|e| Error::Internal(format!("roll secrets' keys for {} couldn't be listed: {e:#}", env.name)))?;
            let gone: Vec<String> = rec.names.iter().filter(|n| listed.iter().any(|k| k.name == **n && k.link_key_of(kind, r#ref))).cloned().collect();
            let log = self.logs.sink(format!("env:{}/{}", svc.id, env.name), crate::logs::Stream::System);
            if !gone.is_empty() {
                match self.deps.secrets.write_folder(who, &svc.project, &env.name, &svc.id, Vec::new(), gone.clone(), true, &format!("{}'s {} {ref} link, unlinked through roll apps", svc.name, kind.as_str())).await {
                    // Counts, never names: they were listed as roll apps, and the log's and audit's
                    // readers may not read the environment in roll secrets.
                    Ok(FolderWrite::Applied { .. }) => log.line(format!("links: {} {ref}'s {} key(s) deleted from {folder} (unlinked)", kind.as_str(), gone.len())),
                    Ok(FolderWrite::Requested { id }) => {
                        rec.request = Some(id.clone());
                        let (sid, e, r, rc) = (svc.id.clone(), env.name.clone(), r#ref.to_string(), rec.clone());
                        self.db(move |s| s.put_link_keys(&sid, &e, kind, &r, &rc)).await?;
                        log.line(format!("links: {} {ref}'s {} key(s) stay in {folder} until roll secrets' change request {id} is applied; the link stays until then", kind.as_str(), gone.len()));
                        return Err(Error::Conflict(format!("{} {ref} stays linked: deleting its keys in {}'s {folder} needs approval (roll secrets' change request {id}); once it's applied, unlink again", kind.as_str(), env.name)));
                    }
                    Err(e) => {
                        // A stale session: asked to confirm it's them, and it stays linked meanwhile.
                        if let Some(why) = integrations::StepUp::of(&e) {
                            return Err(Error::StepUpRequired(why));
                        }
                        self.audit("variables.move_refused", service, &env.name, by.clone(), json!({ "folder": folder, "unlink": { "kind": kind.as_str(), "ref": r#ref, "keys": gone.len() }, "why": format!("{e:#}") })).await;
                        return Err(Error::Forbidden(format!("{} {ref} stays linked: its keys in {}'s {folder} can't be deleted as you ({e:#})", kind.as_str(), env.name)));
                    }
                }
            }
            let (sid, e, r) = (svc.id.clone(), env.name.clone(), r#ref.to_string());
            self.db(move |s| s.put_link_keys(&sid, &e, kind, &r, &crate::store::LinkKeys::default())).await?;
        }
        Ok(())
    }

    // ── domains ──

    fn target(&self, slug: &str) -> String {
        self.cfg.cname_target.clone().unwrap_or_else(|| format!("{slug}.{}", self.cfg.domain))
    }

    /// The records a custom domain needs. A CNAME to an environment's own target proves the
    /// hostname is its owner's; a shared target (`cname_target`, Cloudflare for SaaS) is every
    /// tenant's, so there the TXT challenge proves it and the CNAME only routes ("both").
    fn record(&self, host: &str) -> &'static str {
        match record_for(host) {
            "cname" if self.cfg.cname_target.is_some() => "both",
            r => r,
        }
    }

    pub async fn domains(self: &Arc<Self>, service: &str, env: &str) -> Result<Vec<Domain>> {
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        let (sid, e) = (service.to_string(), env.to_string());
        let (mut custom, proving) = self.db(move |s| Ok((s.domains(&sid, &e)?, s.domains_proving_txt(&sid)?))).await?;
        let target = self.target(&row.slug);
        let issues = self.deps.tls.issues();
        for d in &mut custom {
            d.target = target.clone();
            d.record = self.record(&d.hostname);
            // Pending since its service came from another owner: its TXT record too.
            if proving.contains(&d.hostname) && d.record == "cname" {
                d.record = "both";
            }
            if !issues {
                (d.tls, d.tls_error) = (TlsStatus::None, None);
            }
        }
        let own = Domain {
            hostname: format!("{}.{}", row.slug, self.cfg.domain),
            record: "none",
            kind: DomainKind::Roll,
            status: DomainStatus::Active,
            target: String::new(),
            token: String::new(),
            error: None,
            // The edge's wildcard covers it.
            tls: if self.cfg.scheme == "https" { TlsStatus::Issued } else { TlsStatus::None },
            tls_error: None,
            created_at: row.created_at,
            redirect_to: None,
            port: None,
        };
        Ok(std::iter::once(own).chain(custom).collect())
    }

    pub async fn add_domain(self: &Arc<Self>, service: &str, env: &str, body: Value) -> Result<Domain> {
        // What a hostname names is about to change: no host answer kept from before.
        self.hosts_changed();
        let host = body.get("hostname").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("hostname is required".into()))?;
        let mut reserved: Vec<&str> = self.cfg.reserved.iter().map(String::as_str).collect();
        reserved.push(&self.cfg.domain);
        let host = check_hostname(host, &reserved)?;
        if host.starts_with("*.") && self.deps.tls.issues() && !self.deps.tls.wildcards() {
            return Err(Error::BadRequest(format!("{host}: a wildcard's certificate needs DNS-01, which this node's certificates don't do yet; add the names it would cover one by one")));
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        let tls = if self.deps.tls.issues() { TlsStatus::Pending } else { TlsStatus::None };
        let (sid, e, h) = (service.to_string(), env.to_string(), host.clone());
        let mut d = self.db(move |s| s.add_domain(&sid, &e, &h, tls)).await?;
        self.hosts_changed();
        // Only now, accepted and claimed, does the hostname go to the certificate's provider.
        if let Some((tls, tls_error)) = self.refresh_tls(&host).await {
            (d.tls, d.tls_error) = (tls, tls_error);
        }
        d.target = self.target(&row.slug);
        d.record = self.record(&d.hostname);
        Ok(d)
    }

    /// Ask the certificate's provider where a custom domain's certificate is, and keep the answer.
    /// `None`: the provider doesn't say (the edge reports on its own) or nothing issues.
    async fn refresh_tls(self: &Arc<Self>, host: &str) -> Option<(TlsStatus, Option<String>)> {
        if !self.deps.tls.issues() {
            return None;
        }
        let (tls, error) = match self.deps.tls.ensure(host).await {
            Ok(Some(state)) => state,
            Ok(None) => return None,
            // The provider didn't answer: still pending, saying why; checked again later.
            Err(e) => (TlsStatus::Pending, Some(format!("{e:#}"))),
        };
        let error = match tls == TlsStatus::Pending && error.is_none() {
            true => self.not_pointed_here(host).await,
            false => error,
        };
        let (h, err) = (host.to_string(), error.clone());
        self.db(move |s| s.set_domain_tls(&h, tls, err.as_deref())).await.ok()?;
        Some((tls, error))
    }

    /// What keeps a hostname's certificate waiting, where its provider issues one only once the
    /// name leads to the shared target: the TXT record proves whose it is, and can be there long
    /// before the CNAME. `None`: it leads there (or the target is the environment's own).
    async fn not_pointed_here(&self, host: &str) -> Option<String> {
        let target = self.cfg.cname_target.clone()?;
        let cnames = self.deps.resolver.cname(host).await;
        if cnames.contains(&target) {
            return None;
        }
        let addresses = self.deps.resolver.addresses(host).await;
        // An apex's ALIAS answers with the target's own addresses.
        if !addresses.is_empty() && self.deps.resolver.addresses(&target).await.iter().any(|a| addresses.contains(a)) {
            return None;
        }
        let seen = crate::model::DnsSeen { cnames, txts: vec![String::new()], host_txts: Vec::new(), addresses };
        Some(crate::model::domain_diagnosis(host, &target, &crate::model::challenge_name(host), "", &seen, true))
    }

    /// A custom domain's certificate state, from whatever issues it (the edge's reports).
    pub async fn set_domain_tls(self: &Arc<Self>, host: &str, tls: TlsStatus, error: Option<String>) -> Result<bool> {
        let h = host.to_ascii_lowercase();
        self.db(move |s| s.set_domain_tls(&h, tls, error.as_deref())).await
    }

    /// Every active custom domain's hostname (what the edge holds certificates for).
    pub async fn active_custom_domains(self: &Arc<Self>) -> Result<Vec<String>> {
        self.db(|s| s.active_custom_domains()).await
    }

    /// Check a custom domain's DNS now (a CNAME to its target, or the TXT challenge), and where
    /// its certificate is.
    pub async fn verify_domain(self: &Arc<Self>, service: &str, env: &str, host: &str) -> Result<Domain> {
        // What a hostname names is about to change: no host answer kept from before.
        self.hosts_changed();
        let h = host.to_ascii_lowercase();
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        let found = {
            let h = h.clone();
            self.db(move |s| s.domain_owner(&h)).await?
        };
        let Some((_, _, mut d)) = found.filter(|(s, e, _)| s == service && e == env) else {
            return Err(Error::NotFound(format!("{h} isn't a domain of {service} in {env}")));
        };
        let svc_id = service.to_string();
        let target = self.target(&row.slug);
        let cnames = self.deps.resolver.cname(&h).await;
        let cname_ok = cnames.contains(&target);
        let challenge = crate::model::challenge_name(&h);
        let txts = self.deps.resolver.txt(&challenge).await;
        let txt_ok = txts.contains(&d.token);
        // A domain that came with its service from another owner is proved by its new token's
        // TXT record alone, as on a shared target: its CNAME still points here from before, and
        // whoever holds its DNS hasn't said yes to the new owner.
        let proving = self.db(move |s| s.domains_proving_txt(&svc_id)).await?.contains(&h);
        let shared = self.cfg.cname_target.is_some() || proving;
        let (status, error) = if txt_ok || (cname_ok && !shared) {
            (DomainStatus::Active, None)
        } else {
            // What DNS answered instead, and the likely mistake in it.
            let seen = crate::model::DnsSeen {
                cnames,
                txts,
                host_txts: self.deps.resolver.txt(&h).await,
                addresses: if cname_ok { Vec::new() } else { self.deps.resolver.addresses(&h).await },
            };
            (DomainStatus::Pending, Some(crate::model::domain_diagnosis(&h, &target, &challenge, &d.token, &seen, shared)))
        };

        let (hh, err) = (h.clone(), error.clone());
        self.db(move |s| s.set_domain_status(&hh, status, err.as_deref())).await?;
        self.hosts_changed();

        if let Some((tls, tls_error)) = self.refresh_tls(&h).await {
            (d.tls, d.tls_error) = (tls, tls_error);
        }
        d.status = status;
        d.error = error;
        d.target = target;
        d.record = self.record(&d.hostname);
        if proving && status != DomainStatus::Active && d.record == "cname" {
            d.record = "both";
        }
        Ok(d)
    }

    /// `POST …/domains/{host}/claim` (Vercel's "this domain is linked to another team"): take a
    /// hostname another environment holds by proving it's yours. The first ask answers the TXT
    /// record to add (`_roll-challenge.<host>`, a token of this environment's own, beside any value
    /// there); once DNS has it, the next ask moves the domain here in one write, verified, and the
    /// holder is told (`domain.expired`, `reason: claimed`).
    pub async fn claim_domain(self: &Arc<Self>, service: &str, env: &str, host: &str) -> Result<Value> {
        let h = host.to_ascii_lowercase();
        let mut reserved: Vec<&str> = self.cfg.reserved.iter().map(String::as_str).collect();
        reserved.push(&self.cfg.domain);
        let h = check_hostname(&h, &reserved)?;
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| s.environment(&sid, &e)).await?;
        let (sid, e, hh) = (service.to_string(), env.to_string(), h.clone());
        let Some(token) = self.db(move |s| s.claim_token(&hh, &sid, &e)).await? else {
            return Err(Error::BadRequest(format!("{h} isn't another environment's custom domain: add it (POST …/domains)")));
        };
        let challenge = crate::model::challenge_name(&h);
        if !self.deps.resolver.txt(&challenge).await.contains(&token) {
            return Ok(json!({ "claimed": false, "txt": { "name": challenge, "value": token } }));
        }
        self.hosts_changed();
        let tls = if self.deps.tls.issues() { TlsStatus::Pending } else { TlsStatus::None };
        let (sid, e, hh, t) = (service.to_string(), env.to_string(), h.clone(), token.clone());
        let Some((from_svc, from_env)) = self.db(move |s| s.take_domain(&hh, &sid, &e, &t, tls)).await? else {
            return Err(Error::Refused(Code::Stale, format!("{h} moved meanwhile: ask again")));
        };
        self.hosts_changed();
        tracing::info!(host = %h, from_service = %from_svc, from_env = %from_env, service, env, "apps: a domain was claimed by proving it");
        // The provider's hostname is let go and asked for again, for this environment.
        self.release_domains(std::slice::from_ref(&h)).await;
        self.refresh_tls(&h).await;
        let d = self.domains(service, env).await?.into_iter().find(|d| d.hostname == h).ok_or_else(|| Error::Internal(format!("{h} was claimed but isn't listed")))?;
        Ok(json!({ "claimed": true, "domain": d }))
    }

    // ── a project's preview domain (docs/apps/README.md, "A project's preview domain") ──

    /// Where a project's preview domain's CNAME points (a name of roll's that reaches it).
    fn preview_target(&self, project: &str) -> String {
        self.target(&format!("previews-{}", project.strip_prefix("prj_").unwrap_or(project)))
    }

    fn preview_domain_view(&self, project: &str, (hostname, status, token, error, created_at): store::PreviewDomainRow) -> Domain {
        Domain {
            record: self.record(&hostname),
            target: self.preview_target(project),
            hostname,
            kind: DomainKind::Custom,
            status,
            token,
            error,
            // Plain HTTP until wildcard certificates (DNS-01) are issued here.
            tls: TlsStatus::None,
            tls_error: None,
            created_at,
            redirect_to: None,
            port: None,
        }
    }

    /// `GET /v1/apps/projects/{project}/preview-domain`.
    pub async fn preview_domain(self: &Arc<Self>, project: &str) -> Result<Domain> {
        let p = project.to_string();
        let row = self.db(move |s| s.preview_domain(&p)).await?.ok_or_else(|| Error::NotFound(format!("{project} has no preview domain")))?;
        Ok(self.preview_domain_view(project, row))
    }

    /// `POST /v1/apps/projects/{project}/preview-domain {hostname}`: a wildcard (`*.preview.acme.dev`)
    /// its preview environments answer under, by their `preview_host`; pending until its DNS is
    /// verified, as a custom domain is. One a project (a new one replaces it).
    pub async fn set_preview_domain(self: &Arc<Self>, project: &str, body: Value) -> Result<Domain> {
        self.project_name(project)?;
        let host = body.get("hostname").and_then(Value::as_str).ok_or_else(|| Error::BadRequest("hostname is a wildcard like *.preview.acme.dev".into()))?;
        let mut reserved: Vec<&str> = self.cfg.reserved.iter().map(String::as_str).collect();
        reserved.push(&self.cfg.domain);
        let host = check_hostname(host, &reserved)?;
        if !host.starts_with("*.") {
            return Err(Error::BadRequest("hostname is a wildcard like *.preview.acme.dev (its previews are the names one label under it)".into()));
        }
        let (p, h) = (project.to_string(), host.clone());
        self.db(move |s| s.set_preview_domain(&p, &h)).await?;
        self.hosts_changed();
        self.preview_domain(project).await
    }

    /// `POST …/preview-domain/verify`: its DNS checked as a custom domain's is (the TXT challenge,
    /// or the CNAME to its own target where that target is the project's alone).
    pub async fn verify_preview_domain(self: &Arc<Self>, project: &str) -> Result<Domain> {
        let p = project.to_string();
        let (host, _, token, _, _) = self.db(move |s| s.preview_domain(&p)).await?.ok_or_else(|| Error::NotFound(format!("{project} has no preview domain")))?;
        let target = self.preview_target(project);
        let cnames = self.deps.resolver.cname(&host).await;
        let cname_ok = cnames.contains(&target);
        let challenge = crate::model::challenge_name(&host);
        let txts = self.deps.resolver.txt(&challenge).await;
        let shared = self.cfg.cname_target.is_some();
        let (status, error) = if txts.contains(&token) || (cname_ok && !shared) {
            (DomainStatus::Active, None)
        } else {
            let seen = crate::model::DnsSeen { cnames, txts, host_txts: self.deps.resolver.txt(&host).await, addresses: if cname_ok { Vec::new() } else { self.deps.resolver.addresses(&host).await } };
            (DomainStatus::Pending, Some(crate::model::domain_diagnosis(&host, &target, &challenge, &token, &seen, shared)))
        };
        let (p, err) = (project.to_string(), error.clone());
        self.db(move |s| s.set_preview_domain_status(&p, status, err.as_deref())).await?;
        self.hosts_changed();
        self.preview_domain(project).await
    }

    /// `DELETE …/preview-domain`.
    pub async fn delete_preview_domain(self: &Arc<Self>, project: &str) -> Result<()> {
        let p = project.to_string();
        if !self.db(move |s| s.delete_preview_domain(&p)).await? {
            return Err(Error::NotFound(format!("{project} has no preview domain")));
        }
        self.hosts_changed();
        Ok(())
    }

    pub async fn delete_domain(self: &Arc<Self>, service: &str, env: &str, host: &str) -> Result<()> {
        // What a hostname names is about to change: no host answer kept from before.
        self.hosts_changed();
        let (sid, e, h) = (service.to_string(), env.to_string(), host.to_ascii_lowercase());
        self.db(move |s| s.delete_domain(&sid, &e, &h)).await?;
        self.hosts_changed();
        self.release_domains(&[host.to_ascii_lowercase()]).await;
        Ok(())
    }

    /// Tell the certificate's provider these hostnames are gone (their rows already are, so the
    /// claim is free whatever it answers).
    async fn release_domains(&self, hosts: &[String]) {
        for h in hosts {
            if let Err(e) = self.deps.tls.remove(h).await {
                tracing::warn!(host = %h, error = %e, "apps: a removed domain is still at its certificate's provider");
            }
        }
    }

    /// Remove the custom domains still unverified `older_than` after they were added: the
    /// hostname is free for its real owner. Returns them.
    pub async fn expire_domain_claims(self: &Arc<Self>, older_than: Duration) -> Result<Vec<String>> {
        // What a hostname names is about to change: no host answer kept from before.
        self.hosts_changed();
        let age = older_than.as_millis() as i64;
        // The database's clock, which stamped them.
        let expired = self.db(move |s| s.expire_domain_claims(s.now()? - age)).await?;
        self.hosts_changed();
        let hosts: Vec<String> = expired.into_iter().map(|(svc, env, h)| {
            tracing::info!(service = %svc, env = %env, host = %h, "apps: an unverified custom domain expired");
            h
        }).collect();
        self.release_domains(&hosts).await;
        Ok(hosts)
    }

    /// `PATCH …/domains/{host} {redirect_to?, port?}`: send a custom domain's requests to another
    /// of the environment's hostnames (its own, or another custom domain that doesn't redirect),
    /// or (`null`) serve them again; `port`: to another of the app's ports, published from the
    /// next deploy (`null`: the service's own). A field left out stays as it is.
    pub async fn patch_domain(self: &Arc<Self>, service: &str, env: &str, host: &str, body: Value, actor: Option<String>) -> Result<Domain> {
        let o = body.as_object().cloned().unwrap_or_default();
        only_fields(&o, &["redirect_to", "port"])?;
        let h = host.to_ascii_lowercase();
        let all = self.domains(service, env).await?;
        if !all.iter().any(|d| d.kind == DomainKind::Custom && d.hostname == h) {
            return Err(Error::NotFound(format!("{h} isn't a custom domain of {service} in {env}")));
        }
        let port = match o.get("port") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => match v.as_u64() {
                Some(p) if (1..=65535).contains(&p) => Some(Some(p as u16)),
                _ => return Err(Error::BadRequest("port is the app's port this hostname goes to (1–65535), or null".into())),
            },
        };
        if let Some(Some(_)) = port {
            let (sid, e) = (service.to_string(), env.to_string());
            let (svc, row) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await?;
            if svc.run.tcp || svc.run.udp || svc.run.kind != crate::model::RunType::Web {
                return Err(Error::BadRequest("port is for a web service's custom domain".into()));
            }
            // Its instances answer rolld through their sandbox's socket, on their own port.
            if row.egress.closed() {
                return Err(Error::Conflict("a closed environment's instances are reached on their own port only".into()));
            }
        }
        let to = match o.get("redirect_to") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(t)) => Some(Some(t.trim().trim_end_matches('.').to_ascii_lowercase())),
            Some(_) => return Err(Error::BadRequest("redirect_to is a hostname or null".into())),
        };
        if let Some(Some(t)) = &to {
            if t.starts_with("*.") {
                return Err(Error::BadRequest("redirect_to is one hostname, not a wildcard".into()));
            }
            let target = all.iter().find(|d| &d.hostname == t).ok_or_else(|| Error::BadRequest(format!("{t} isn't a hostname of this environment")))?;
            if *t == h || target.redirect_to.is_some() {
                return Err(Error::BadRequest("redirect_to is another hostname of the environment that serves it (no loops or chains)".into()));
            }
            if all.iter().any(|d| d.redirect_to.as_deref() == Some(h.as_str())) {
                return Err(Error::BadRequest(format!("another domain redirects to {h}: it serves, so it can't redirect")));
            }
        }
        let mut entries = Vec::new();
        if let Some(t) = &to {
            entries.push(Audit::service("domain.redirect", service, env, actor.clone(), json!({ "hostname": h, "redirect_to": t })));
        }
        if let Some(p) = port {
            entries.push(Audit::service("domain.port", service, env, actor, json!({ "hostname": h, "port": p })));
        }
        let hh = h.clone();
        // Both in one write, with their entries.
        self.audited(entries, move |s| s.patch_domain(&hh, to.as_ref().map(Option::as_deref), port)).await?;
        // What a hostname names changed: no host answer kept from before.
        self.hosts_changed();
        self.domains(service, env).await?.into_iter().find(|d| d.hostname == h).ok_or_else(|| Error::NotFound(h.clone()))
    }

    /// Where an active custom domain redirects, if it does.
    pub async fn redirect_for_host(self: &Arc<Self>, host: &str) -> Option<String> {
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if host.ends_with(&format!(".{}", self.cfg.domain)) {
            return None;
        }
        self.active_domain(&host).await.and_then(|(_, _, d)| d.redirect_to)
    }

    /// The active custom domain a hostname is: its own, else the wildcard one label above it.
    async fn active_domain(self: &Arc<Self>, host: &str) -> Option<(String, String, Domain)> {
        let exact = host.to_string();
        if let Some(d) = self.db(move |s| s.serving_domain(&exact)).await.ok().flatten().filter(|(_, _, d)| d.status == DomainStatus::Active) {
            return Some(d);
        }
        let wild = crate::model::covering_wildcard(host)?;
        self.db(move |s| s.serving_domain(&wild)).await.ok().flatten().filter(|(_, _, d)| d.status == DomainStatus::Active)
    }

    /// [`Apps::db`] for a change someone made, with its audit entries: they commit in the same
    /// transaction as the change's first write. A change that fails, or writes nothing, has none.
    pub async fn audited<T: Send + 'static>(self: &Arc<Self>, entries: impl IntoIterator<Item = Audit>, f: impl FnOnce(&Store) -> Result<T> + Send + 'static) -> Result<T> {
        self.audit_scope(Arc::new(audit::Pending::new(entries.into_iter().collect())), self.db(f)).await
    }

    /// `change`, a change of several store calls (each through [`Apps::db`], here or in what it
    /// calls), with `p`'s entries: the first write any of them makes commits them. A change that
    /// wrote nothing (a statement that matched no row) has none.
    ///
    /// The change runs boxed: the scope wraps whole request paths (a hook's deploy), and in a
    /// debug build their poll frames stacked under it overflow a worker's stack.
    pub(crate) async fn audit_scope<T>(self: &Arc<Self>, p: Arc<audit::Pending>, change: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        AUDIT.scope(p, Box::pin(change)).await
    }

    /// [`Apps::audit_scope`] for one entry: `change` commits it with its first write.
    pub(crate) async fn audit_change<T>(self: &Arc<Self>, entry: Audit, change: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.audit_scope(Arc::new(audit::Pending::new(vec![entry])), change).await
    }

    /// `change` with an entry that says what it did only once it's done (what it made, a
    /// before→after, often over many writes): the entry is kept with the change's first write,
    /// then finished with `more(&outcome)` ([`Apps::finish_audit`]; `None`: it did nothing to
    /// record after all, and the kept entry goes).
    pub(crate) async fn audit_deferred<T>(self: &Arc<Self>, entry: Audit, change: impl std::future::Future<Output = Result<T>>, more: impl FnOnce(&Result<T>) -> Option<Vec<(&'static str, Value)>>) -> Result<T> {
        let p = Arc::new(audit::Pending::deferred(entry));
        let out = self.audit_scope(p.clone(), change).await;
        self.finish_audit(&p, out.is_ok(), more(&out)).await;
        out
    }

    /// A deferred entry's change is done ([`audit::Pending::deferred`]): its entry, with `more`
    /// in its data, moved to `events` in one write (`None`: dropped). One no write kept goes in
    /// on its own when the change answered `ok` (it changed nothing new), and not at all when it
    /// failed.
    pub(crate) async fn finish_audit(self: &Arc<Self>, p: &audit::Pending, ok: bool, more: Option<Vec<(&str, Value)>>) {
        let (Some(id), Some(entry)) = (p.deferred_id().map(str::to_string), p.entries().first().cloned()) else { return };
        let full = more.map(|m| m.into_iter().fold(entry, |a, (k, v)| a.with(k, v)));
        if !p.written() {
            if let Some(full) = full.filter(|_| ok) {
                let _ = self.audited([full], |s| s.commit_audit()).await;
            }
            return;
        }
        let f2 = full.clone();
        match self.db(move |s| s.finish_audit(&id, f2.as_ref())).await {
            Ok(true) => self.audit_written(full.as_slice()),
            Ok(false) => {}
            // Kept in `audit_pending`: the sweep publishes it as it was first written.
            Err(err) => tracing::warn!(error = %err, "apps: an audit entry wasn't finished"),
        }
    }

    /// Once entries are in `events`: to the drains that take `audit` too (a SIEM's copy; best
    /// effort as drains are: webhooks follow the event log, durably), and the service's followers.
    fn audit_written(&self, entries: &[Audit]) {
        for e in entries {
            let (key, text) = e.drain_copy();
            let line = crate::logs::LogLine { t: code_sql::now_ms(), stream: crate::logs::Stream::System, instance: None, deployment: None, text, level: None, trace: None };
            self.logs.to_drains(&key, line);
            if !e.service_id().is_empty() {
                self.changed(e.service_id());
            }
        }
    }

    /// The audit entry for something done outside the database, once it's done: a container's
    /// action, a read of values or files, another product's call. A change the store makes goes
    /// through [`Apps::audited`] instead, in the change's own write.
    pub async fn audit(self: &Arc<Self>, what: &str, service: &str, env: &str, actor: Option<String>, data: Value) {
        if let Err(err) = self.audited([Audit::service(what, service, env, actor, data)], |s| s.commit_audit()).await {
            tracing::warn!(service, error = %err, "apps: an audit entry wasn't written");
        }
    }

    /// `GET /v1/apps/projects/{project}/activity`: its own changes and every service's, newest first.
    pub async fn project_activity(self: &Arc<Self>, project: &str, q: crate::store::ActivityFilter, limit: usize) -> Result<Vec<Event>> {
        let p = project.to_string();
        self.db(move |s| s.project_activity(&p, &q, limit)).await
    }

    /// `GET /v1/apps/services/{id}/activity`: its audit trail, newest first.
    pub async fn activity(self: &Arc<Self>, service: &str, all: bool, before: Option<i64>) -> Result<Vec<Event>> {
        let sid = service.to_string();
        self.db(move |s| {
            s.service(&sid)?;
            s.activity(&sid, 200, all, before)
        })
        .await
    }

    /// The environment a request's `Host` names: a generated hostname, or an active custom domain.
    /// The service and environment a hostname is, and the deployment when it's one's own
    /// (`<deployment>--<slug>`: the id without `dep_`).
    pub async fn env_for_host(self: &Arc<Self>, host: &str) -> Option<HostTarget> {
        // Every request asks: kept a second (another node's change shows within it), and
        // forgotten at once on any change here. It was two queries a request, about 150 µs of the
        // proxy's 260 (a release build, on real Docker).
        // Kept by the name itself (no port, any case, no trailing dot), and only a name that is
        // one (253 bytes at most) and names something: anyone can send any Host, and a miss isn't
        // worth a slot.
        let key = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h).trim_end_matches('.').to_ascii_lowercase();
        if key.is_empty() || key.len() > 253 {
            return None;
        }
        let generation = self.hosts_gen.load(std::sync::atomic::Ordering::SeqCst);
        if let Some((at, g, v)) = self.hosts.lock().get(&key).cloned()
            && g == generation
            && at.elapsed() < self.cfg.host_ttl
        {
            return v;
        }
        let v = self.env_for_host_now(host).await;
        if v.is_some() {
            let mut cache = self.hosts.lock();
            if cache.len() >= 10_000 {
                cache.clear();
            }
            cache.insert(key, (Instant::now(), generation, v.clone()));
        }
        v
    }

    async fn env_for_host_now(self: &Arc<Self>, host: &str) -> Option<HostTarget> {
        let found = self.host_target(host).await?;
        // A private service has no public names: the same 404 as an address nobody has, read
        // from its settings now (making it private takes effect at once, not with a deploy).
        let sid = found.0.clone();
        // A TCP or UDP service's port isn't HTTP: its names don't serve it.
        self.db(move |s| s.service(&sid)).await.ok().is_some_and(|svc| svc.run.public && !svc.run.tcp && !svc.run.udp).then_some(found)
    }

    async fn host_target(self: &Arc<Self>, host: &str) -> Option<HostTarget> {
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some(label) = host.strip_suffix(&self.cfg.domain).and_then(|s| s.strip_suffix('.')).filter(|s| !s.contains('.')) {
            let slug = label.to_string();
            if let Some(e) = self.db(move |s| s.environment_by_slug(&slug)).await.ok().flatten() {
                return Some((e.service, e.name, None, None));
            }
            let (dep, slug) = label.split_once("--").filter(|(d, s)| d.len() == 12 && d.bytes().all(|b| b.is_ascii_alphanumeric()) && !s.is_empty())?;
            let (dep, slug) = (format!("dep_{dep}"), slug.to_string());
            return self.db(move |s| s.environment_by_slug(&slug)).await.ok().flatten().map(|e| (e.service, e.name, Some(dep), None));
        }
        if let Some((s, e, d)) = self.active_domain(&host).await {
            return Some((s, e, None, d.port));
        }
        // One label under a project's active preview domain: the environment that answers to it
        // (any other label is none of roll apps': rolld's own previews may serve it).
        let (label, rest) = host.split_once('.')?;
        let (wild, label) = (format!("*.{rest}"), label.to_string());
        self.db(move |s| s.preview_target(&wild, &label)).await.ok().flatten().map(|(s, e)| (s, e, None, None))
    }

    /// What the environment's public names let through ([`live::Gate`]): the live state's copy,
    /// read from the store the first time after a change. Unreadable: the store's error.
    pub(crate) async fn gate(self: &Arc<Self>, live: &EnvLive) -> Result<Arc<live::Gate>> {
        if let Some(g) = live.gate() {
            return Ok(g);
        }
        let seen = live.gate_gen();
        let (sid, e) = (live.service.clone(), live.env.clone());
        let (row, traces, file) = self.db(move |s| Ok((s.environment(&sid, &e)?, s.traces_on(&sid, &e)?, s.active_edge(&sid, &e)?))).await?;
        let allow = row.allow_ips.iter().filter_map(|r| r.cidr.parse::<ipnet::IpNet>().ok()).collect();
        // What the live deployment's roll.toml adds: only ever tighter (`live::Gate`).
        let file = file.map(|f| f.resolve(&row.name, row.ephemeral)).unwrap_or_default();
        // The environment's challenge key, made the first time a rule needs it (every node reads the same).
        let attack = self.attack(&live.service, &live.env).await?;
        let challenge_key = match row.firewall.iter().chain(&file.firewall).any(|r| r.action == crate::model::FirewallAction::Challenge) || attack != Default::default() {
            true => {
                let (k, v) = (format!("challenge_key:{}/{}", live.service, live.env), crate::model::random(32));
                Some(self.db(move |s| s.state_or(&k, &v)).await?.into_bytes())
            }
            false => None,
        };
        let fork_csp = match row.ephemeral && row.egress.closed() && self.deps.runtime.closes_egress() {
            true => self.fork_policy(&live.service, &row.name).await,
            false => None,
        };
        let g = Arc::new(live::Gate {
            fork_csp,
            maintenance: row.maintenance,
            allow,
            rate: crate::model::RateLimit::stricter(row.rate_limit, file.rate_limit),
            firewall: row.firewall,
            file_firewall: file.firewall,
            file_headers: file.headers,
            pages: row.pages,
            preview: row.ephemeral,
            headers: row.headers,
            hsts: row.hsts.as_ref().and_then(|h| axum::http::HeaderValue::from_str(&h.value()).ok()),
            routes: row.routes, traces, vitals: row.vitals, csp_reports: row.csp_reports, challenge_key, attack_until: attack.until, split: row.split, mirror: row.mirror, snippets: snippets_of(&row.snippets),
            redirects: row.redirects.as_deref().map(crate::site_rules::EnvRedirects::parse).filter(|r| !r.is_empty()).map(Arc::new) });
        live.set_gate(g.clone(), seen);
        Ok(g)
    }

    /// A fork's preview's Content-Security-Policy (roll previews' own proxy's, `fork_policy` in
    /// roll-previews): its own origins are the same preview environment's across the project's
    /// services ([`Apps::preview_hosts`]: generated hosts, labels under the project's preview
    /// domain and custom domains); inline scripts, eval, `data:` and `blob:` stay allowed, so
    /// pages run as before, but nothing loads from or is sent to another site.
    async fn fork_policy(self: &Arc<Self>, service: &str, env: &str) -> Option<axum::http::HeaderValue> {
        let hosts = self.preview_hosts(service, env).await?;
        // Each as a host source (with its port), never a scheme: the page's own applies.
        let mut own: Vec<String> = hosts.origins().map(|o| o.split_once("://").map_or(o, |(_, rest)| rest).to_string()).collect();
        own.sort();
        own.dedup();
        let own = own.join(" ");
        axum::http::HeaderValue::from_str(&format!("default-src 'self' {own} 'unsafe-inline' 'unsafe-eval' data: blob:; form-action 'self' {own}; base-uri 'self'")).ok()
    }

    /// Where a preview's feedback button reads what's been said (roll previews, once it's on this
    /// node). Set once.
    /// Builds read and write their project's layers in roll storage from now on
    /// ([`layer_cache`]), on a builder that takes them ([`runtime::Builder::takes_remote_layers`]).
    pub fn set_layer_cache(&self, cache: layer_cache::LayerCache) {
        let _ = self.layer_cache.set(Arc::new(cache));
    }

    pub fn set_feedback_notes(&self, notes: Arc<dyn integrations::FeedbackNotes>) {
        let _ = self.notes.set(notes);
    }

    pub(crate) fn feedback_notes(&self) -> Option<Arc<dyn integrations::FeedbackNotes>> {
        self.notes.get().cloned()
    }

    /// Where a preview environment's host checks a share link (roll previews, once it's on this
    /// node). Set once.
    pub fn set_preview_shares(&self, shares: Arc<dyn integrations::PreviewShares>) {
        let _ = self.shares.set(shares);
    }

    pub(crate) fn preview_shares(&self) -> Option<Arc<dyn integrations::PreviewShares>> {
        self.shares.get().cloned()
    }

    /// What asks whether a saved query's link's maker may still make it (rolld, from roll-access).
    /// Set once; unset, only the operator's links read.
    pub fn set_link_makers(&self, makers: Arc<dyn integrations::LinkMakers>) {
        let _ = self.link_makers.set(makers);
    }

    pub(crate) fn link_makers(&self) -> Option<Arc<dyn integrations::LinkMakers>> {
        self.link_makers.get().cloned()
    }

    /// roll previews' snapshots from a team's tests (`POST /__roll/snapshot`). Set once.
    pub fn set_preview_snapshots(&self, s: Arc<dyn integrations::PreviewSnapshots>) {
        let _ = self.preview_snapshots.set(s);
    }

    /// Who pays for a project's services ([`integrations::Payers`]). Set once.
    pub fn set_payers(&self, p: Arc<dyn integrations::Payers>) {
        let _ = self.payers.set(p);
    }

    /// What writes a customer's DNS records with their token (`…/domains/{host}/configure`). Set once.
    pub fn set_dns_writer(&self, w: Arc<dyn integrations::DnsWriter>) {
        let _ = self.dns_writer.set(w);
    }

    /// `POST …/domains/{host}/configure {provider, …}` (Vercel's and Netlify's own DNS): the
    /// domain's records written at the customer's DNS provider, then checked. At Cloudflare and
    /// DigitalOcean with their token, a `roll://` reference the caller must be able to reveal,
    /// read as them for this call only (roll secrets' `use_once`); at Route 53 and Cloud DNS with
    /// no key at all: roll's issuer signs a token for the service in this environment, which the
    /// customer's role or workload identity pool trusts ([`dns`]). Nothing of either is kept.
    /// Every call that reaches a provider is audited as `actor`'s (`audit.domain.configured`:
    /// the hostname, where, `replace` and what came of it), a refused one too, since one may
    /// have written or deleted something before it was refused.
    pub async fn configure_domain(self: &Arc<Self>, service: &str, env: &str, host: &str, body: Value, who: integrations::Asker<'_>, actor: Option<String>) -> Result<Domain> {
        let ask = dns::Ask::parse(&body)?;
        let h = host.to_ascii_lowercase();
        let d = self.domains(service, env).await?.into_iter().find(|d| d.hostname == h && d.kind == DomainKind::Custom).ok_or_else(|| Error::NotFound(format!("{h} isn't a domain of {service} in {env}")))?;
        if d.hostname.starts_with("*.") {
            return Err(Error::BadRequest("a wildcard's records are added by hand".into()));
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let svc = self.db(move |s| s.service(&sid)).await?;
        // Tenant-named ids only ever reach fixed hosts; a public address unless tests say otherwise.
        let http = || crate::net::client(self.cfg.allow_private, Duration::from_secs(20));
        let apis = &self.cfg.dns_apis;
        // The writer and the token it's handed: the customer's own, or roll's for the provider to
        // swap for a session.
        let (writer, token): (Arc<dyn integrations::DnsWriter>, String) = match &ask.at {
            dns::At::Cloudflare { token } => {
                let Some(writer) = self.dns_writer.get().cloned() else {
                    return Err(Error::BadRequest("writing DNS records at Cloudflare isn't set up on this node".into()));
                };
                let token = self.dns_token(who, &svc.project, &e, service, token, integrations::DNS_USE, "writing a domain's records at Cloudflare", writer.api()).await?;
                (writer, token)
            }
            dns::At::DigitalOcean { token } => {
                let writer = Arc::new(dns::DigitalOcean::new(http(), apis));
                let token = self.dns_token(who, &svc.project, &e, service, token, integrations::DNS_USE_DIGITALOCEAN, "writing a domain's records at DigitalOcean", dns::DigitalOcean::API).await?;
                (writer, token)
            }
            dns::At::Route53 { role_arn, zone } => (Arc::new(dns::Route53::new(http(), apis, role_arn, zone, service)), self.dns_identity(&svc.project, service, &e).await?),
            dns::At::CloudDns { provider, project, zone, service_account } => (Arc::new(dns::CloudDns::new(http(), apis, provider, project, zone, service_account.as_deref())), self.dns_identity(&svc.project, service, &e).await?),
        };
        // The TXT challenge first where `record` asks for it (it proves the name, whatever the
        // CNAME meets), then the CNAME to its target (Cloudflare flattens one at a zone's apex,
        // which plain DNS can't hold: the other providers refuse it there, by name).
        let wrote: anyhow::Result<Vec<String>> = async {
            if d.record != "cname" {
                writer.put_record(&token, "TXT", &crate::model::challenge_name(&d.hostname), &d.token, false).await?;
            }
            writer.put_record(&token, "CNAME", &d.hostname, &d.target, ask.replace).await
        }
        .await;
        drop((writer, token));
        // Audited whatever came of it: a call that was refused or found addresses in the CNAME's
        // way may have written the challenge, or deleted addresses, before that.
        let mut entry = ask.at.audited();
        entry["hostname"] = json!(d.hostname);
        entry["replace"] = json!(ask.replace);
        entry["result"] = json!(match &wrote {
            Ok(blocking) if blocking.is_empty() => "written",
            Ok(_) => "blocked",
            Err(_) => "failed",
        });
        self.audit("domain.configured", service, env, actor, entry).await;
        let blocking = wrote.map_err(|e| Error::BadRequest(format!("{e:#}")))?;
        if !blocking.is_empty() {
            return Err(Error::Refused(Code::DnsConflict, format!("{} still points elsewhere ({}): send replace: true to swap those records for roll's CNAME", d.hostname, blocking.join(", "))));
        }
        self.verify_domain(service, env, &h).await
    }

    /// The customer's DNS token behind `reference`, read once as `who` for `to` alone, under the
    /// provider's own `use_id` ([`integrations::DNS_USE`], [`integrations::DNS_USE_DIGITALOCEAN`]:
    /// a sensitive key is opted in for one host, never both).
    #[allow(clippy::too_many_arguments)]
    async fn dns_token(&self, who: integrations::Asker<'_>, project: &str, env: &str, service: &str, reference: &str, use_id: &'static str, purpose: &str, to: &'static str) -> Result<String> {
        self.deps.secrets.use_once(who, project, env, service, reference, use_id, purpose, Some(to)).await.map_err(|why| integrations::StepUp::or(why, |why| Error::Forbidden(format!("{reference}: {why:#} (it must be a key you may reveal)"))))
    }

    /// roll's issuer token for `service` in `env` (`sub = roll-apps:<project>:<service>:<env>`)
    /// for the keyless DNS providers (`aud` [`dns::DNS_AUDIENCE`], whichever the cloud: never a
    /// name a tenant chose, which an instance could be given too), five minutes long: what the
    /// customer's role or workload identity pool trusts. Refused as an instance's is (an
    /// untrusted preview, a project that doesn't stand for the service).
    async fn dns_identity(&self, project: &str, service: &str, env: &str) -> Result<String> {
        match self.deps.secrets.issue(project, service, env, dns::DNS_AUDIENCE, dns::TOKEN_TTL).await {
            Ok(Some(token)) => Ok(token),
            Ok(None) => Err(Error::BadRequest("roll's issuer isn't on this node, so there's no token for the provider to trust".into())),
            Err(why) => Err(Error::Forbidden(format!("{why:#}"))),
        }
    }

    /// Where names under a project's preview domain that no environment holds go (roll previews'
    /// router, for its previews on roll's own runtime). Set once.
    pub fn set_preview_router(&self, router: Arc<dyn integrations::PreviewRouter>) {
        let _ = self.preview_router.set(router);
    }

    /// The router for `host` when it's one label under a project's active preview domain that no
    /// environment answers to.
    pub(crate) async fn preview_router_for(self: &Arc<Self>, host: &str) -> Option<Arc<dyn integrations::PreviewRouter>> {
        let router = self.preview_router.get().cloned()?;
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h).trim_end_matches('.').to_ascii_lowercase();
        let (_, rest) = host.split_once('.')?;
        let wild = format!("*.{rest}");
        self.db(move |s| s.preview_domain_active(&wild)).await.ok().filter(|on| *on).map(|_| router)
    }

    /// Where a Git URL service's pushes to branches it doesn't follow go (roll previews). Set once.
    pub fn set_git_pushes(&self, pushes: Arc<dyn integrations::GitPushes>) {
        let _ = self.pushes.set(pushes);
    }

    /// The tokens that name a service by its id (roll-access): what holds a transfer to another
    /// owner, and what's revoked as one lands. Set once.
    pub fn set_service_grants(&self, g: Arc<dyn integrations::ServiceGrants>) {
        let _ = self.service_grants.set(g);
    }

    /// When people were cut off (roll-access's record). Set once; unset, only this node's own
    /// cut-offs end what's open here.
    pub fn set_cut_offs(&self, c: Arc<dyn integrations::CutOffs>) {
        let _ = self.cut_offs.set(c);
    }

    /// Who may still open a project's environments (roll-accounts). Set once.
    pub fn set_visitors(&self, v: Arc<dyn integrations::Visitors>) {
        let _ = self.visitors.set(v);
    }

    /// Where visitors a provider vouches for start signing in (roll-accounts). Set once.
    pub fn set_visitor_sign_in(&self, v: Arc<dyn integrations::VisitorSignIn>) {
        let _ = self.visitor_sign_in.set(v);
    }

    /// How a preview's `bypass_issuers`' keys are fetched: rolld's guarded client (public
    /// addresses, no redirects, bounded). Without one, no CI token opens a preview.
    pub fn set_oidc_fetch(&self, f: Arc<dyn roll_oidc::Fetch + Send + Sync>) {
        let _ = self.oidc.set(f);
    }

    /// Whether CI's OIDC `token` is one `rules` (a preview's `bypass_issuers`) takes: roll-oidc's
    /// one verifier (the signature against the issuer's keys, `iss` exactly, `aud`, `exp`, `nbf`),
    /// its shared-issuer rule asked again at every use, then the subject's pattern and the claims.
    /// Only an issuer a rule names is ever fetched from, never one the token names.
    pub(crate) async fn oidc_admits(&self, rules: &[crate::model::BypassIssuer], token: &str) -> bool {
        let Some(fetch) = self.oidc.get().cloned() else { return false };
        let Some(iss) = roll_oidc::Jwt::parse(token).ok().and_then(|j| j.str("iss").map(|i| i.trim_end_matches('/').to_string())) else { return false };
        let rules: Vec<_> = rules.iter().filter(|b| b.issuer == iss).cloned().collect();
        if rules.is_empty() {
            return false;
        }
        let (keys, token, now) = (self.oidc_keys.clone(), token.to_string(), code_sql::now_ms() / 1000);
        // A key fetch is blocking I/O (bounded by the guarded client).
        tokio::task::spawn_blocking(move || {
            let Ok(jwt) = roll_oidc::Jwt::parse(&token) else { return false };
            rules.iter().any(|rule| {
                if roll_oidc::check_identity(&rule.issuer, &rule.subject, &rule.claims).is_err() {
                    return false;
                }
                if let Err(e) = keys.verify(Some(&*fetch), None, &jwt, &rule.issuer, &rule.audience, now) {
                    if !matches!(e, roll_oidc::Error::Invalid(_)) {
                        tracing::warn!(issuer = %rule.issuer, "a preview's bypass issuer's keys couldn't be had: {e}");
                    }
                    return false;
                }
                roll_oidc::admits(&rule.issuer, &rule.subject, &rule.claims, &jwt).is_ok()
            })
        })
        .await
        .unwrap_or(false)
    }

    /// roll packages, roll's own registry (rolld). Set once.
    pub fn set_packages(&self, p: Arc<dyn integrations::Packages>) {
        let _ = self.packages.set(p);
    }

    /// roll packages, when `image` is in roll's own registry.
    pub(crate) fn roll_registry_of(&self, image: &str) -> Option<Arc<dyn integrations::Packages>> {
        let p = self.packages.get()?;
        (crate::model::registry_host(image).is_some_and(|h| crate::model::registry_key(h) == crate::model::registry_key(p.host()))).then(|| p.clone())
    }

    /// roll's own registry's host, when roll packages is on.
    pub(crate) fn roll_registry_host(&self) -> Option<String> {
        self.packages.get().map(|p| p.host().to_string())
    }

    /// A roll registry image's pull for `service`: pinned, with its login (README, "roll
    /// apps"). Fargate pulls with Secrets Manager credentials, which roll's registry can't give
    /// yet: refused, saying so.
    pub(crate) async fn roll_pull(self: &Arc<Self>, service: &str, image: &str) -> Result<Option<integrations::Pull>> {
        let Some(p) = self.roll_registry_of(image) else { return Ok(None) };
        if self.deps.runtime.name() == "fargate" {
            return Err(Error::BadRequest("Fargate can't pull from roll's registry yet; use the Docker runtime or an ECR copy".into()));
        }
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        let pull = p.pull(&svc.project, service, image).await.map_err(|e| Error::BadRequest(format!("{e:#}")))?;
        if pull.as_ref().is_some_and(|p| p.login.is_some()) {
            self.roll_logins.lock().insert(service.to_string(), code_sql::now_ms());
        }
        Ok(pull)
    }

    /// A push login for `service`'s image (`roll deploy --local-image`, README "An image built on
    /// your machine"): its own package in roll's registry and a token that pushes there only. A
    /// service this can't be for is `no_registry`, which the CLI takes as "upload the archive".
    /// Audited as `registry.login_made` by `actor`, who the token names (never the token).
    pub async fn registry_login(self: &Arc<Self>, service: &str, env: &str, actor: Option<String>) -> Result<serde_json::Value> {
        crate::model::check_name("an environment", env)?;
        let (sid, e) = (service.to_string(), env.to_string());
        let svc = self
            .db(move |s| {
                s.environment(&sid, &e)?;
                s.service(&sid)
            })
            .await?;
        if matches!(svc.source, Source::Upload { function: true }) {
            return Err(Error::BadRequest(crate::function::NOT_AN_IMAGE.into()));
        }
        let Some(p) = self.packages.get() else { return Err(Error::Refused(Code::NoRegistry, "roll packages isn't on this node".into())) };
        if self.deps.runtime.name() == "fargate" {
            return Err(Error::Refused(Code::NoRegistry, "Fargate can't pull from roll's registry yet".into()));
        }
        let login = match p.push_login(&svc.project, service, actor.as_deref()).await.map_err(|e| Error::Internal(format!("{e:#}")))? {
            Ok(l) => l,
            Err(why) => return Err(Error::Refused(Code::NoRegistry, why)),
        };
        self.audit("registry.login_made", service, env, actor, serde_json::json!({ "repository": login.repository, "expires_in": login.expires_in })).await;
        Ok(serde_json::json!({
            "repository": login.repository,
            "url": login.url,
            "username": login.login.username,
            "password": login.login.password,
            "expires_in": login.expires_in,
            "platform": self.deps.runtime.platform(),
        }))
    }

    /// How email reaches people (roll-accounts' mailer). Set once.
    pub fn set_mailbox(&self, mail: Arc<dyn integrations::Mailbox>) {
        let _ = self.mail.set(mail);
    }

    /// roll code's chat ops, for `chat` targets (rolld). Set once.
    pub fn set_chat(&self, chat: Arc<dyn integrations::ChatOps>) {
        let _ = self.chat.set(chat);
    }

    pub(crate) fn chat_ops(&self) -> Option<Arc<dyn integrations::ChatOps>> {
        self.chat.get().cloned()
    }

    /// Who holds which SSH key, for the SSH listener. Set once.
    pub fn set_ssh_keys(&self, keys: Arc<dyn integrations::SshKeys>) {
        let _ = self.ssh_keys.set(keys);
    }

    pub(crate) fn ssh_keys(&self) -> Option<Arc<dyn integrations::SshKeys>> {
        self.ssh_keys.get().cloned()
    }

    /// The API behind the host's gate (rolld's, with every product's routes): a press in chat is
    /// a request through it as the person who pressed, so the gate decides it. Set once.
    pub fn set_gated(&self, api: axum::Router) {
        let _ = self.gated.set(api);
    }

    pub(crate) fn gated(&self) -> Option<axum::Router> {
        self.gated.get().cloned()
    }

    /// The mailbox, when mail goes out.
    pub(crate) fn mailbox(&self) -> Option<Arc<dyn integrations::Mailbox>> {
        self.mail.get().filter(|m| m.on()).cloned()
    }

    /// The project's owner (`usr_…`); none for the operator's projects or without a workspace.
    pub(crate) async fn project_owner(&self, project: &str) -> Option<String> {
        let ws = self.deps.workspace.clone()?;
        let p = project.to_string();
        tokio::task::spawn_blocking(move || ws.get(roll_workspace::Scope::All, &p).ok().map(|p| p.owner)).await.ok().flatten().filter(|o| !o.is_empty())
    }

    /// Where a preview's feedback goes (the preview in roll's dashboard), for a visitor who came
    /// in through its access link, when roll previews turned the button on and the dashboard is
    /// known.
    pub(crate) async fn feedback_target(self: &Arc<Self>, service: &str, env: &str) -> Option<String> {
        let web = self.cfg.web_url.clone()?;
        let preview = env.strip_prefix("pv-")?.to_string();
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await.ok()?;
        (row.ephemeral && row.feedback).then(|| format!("{}/dashboard/projects/{}/previews?preview={preview}", web.trim_end_matches('/'), svc.project))
    }

    /// What a deployment's own URL runs: that deployment of a web service, built and not
    /// removed, in this environment. A service with a volume has none (one instance writes it).
    pub async fn deployment_template(self: &Arc<Self>, service: &str, env: &str, dep: &str) -> Result<live::Template> {
        let (sid, e, d) = (service.to_string(), env.to_string(), dep.to_string());
        let (svc, row, d) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?, s.deployment(&d)?))).await?;
        if d.service != service || d.environment != env || d.image.is_none() || d.status == DeployStatus::Removed {
            return Err(Error::NotFound(format!("no deployment {dep} to run here")));
        }
        if d.run.kind != RunType::Web {
            return Err(Error::Conflict("only a web service's deployments have their own URL".into()));
        }
        if d.run.one_writer() {
            return Err(Error::Conflict("a service with a volume has no deployment URLs: one instance writes the volume (volume.shared lets many)".into()));
        }
        // Waiting for its approvals: nothing of it runs (with the environment's values) before.
        if row.approvals > 0 && d.status == DeployStatus::Ready {
            return Err(Error::Refused(Code::NeedsApproval, format!("{dep} waits for {} approval(s): it runs once approved", row.approvals)));
        }
        // Nor before its leader's release (the migration it may need) went live.
        if d.status == DeployStatus::Ready {
            let id = dep.to_string();
            if let Some(r) = self.db(move |s| s.release_wait(&id)).await?.filter(|r| r.state == ReleaseState::Waiting) {
                return Err(Error::Conflict(format!("{dep} waits for {}'s release ({}): it runs once that went live", r.leader_name, r.leader)));
            }
        }
        // A view with values of its own is kept while its URL is visited (once an hour is enough).
        let touch = { let mut seen = self.viewed_touched.lock(); let stale = seen.get(dep).is_none_or(|at| at.elapsed() > Duration::from_secs(3600)); if stale { if seen.len() > 4096 { seen.retain(|_, at| at.elapsed() < Duration::from_secs(3600)); } seen.insert(dep.to_string(), std::time::Instant::now()); } stale };
        if touch {
            let d = dep.to_string();
            let _ = self.db(move |s| s.touch_deploy_overrides(&d)).await;
        }
        // What the live state serves of it (the active one, a canary, one viewed by its URL), or
        // one made a minute ago: each made again would make a closed environment's placeholders.
        if let Some(t) = self.live(service, env).serving(dep) {
            return Ok((*t).clone());
        }
        if let Some((t, _)) = self.viewed_templates.lock().get(dep).filter(|(_, at)| at.elapsed() < Duration::from_secs(60)) {
            return Ok((**t).clone());
        }
        let t = self.template(&svc.for_env(&row)?, &row, &d).await?;
        let mut kept = self.viewed_templates.lock();
        kept.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(60));
        if kept.len() < 256 {
            kept.insert(dep.to_string(), (Arc::new(t.clone()), std::time::Instant::now()));
        }
        Ok(t)
    }

    // ── logs, metrics, usage ──

    /// An environment's last finished minute in Prometheus' text format (Fly's metrics, Render's
    /// metrics streams): gauges labelled with the service, its id and the environment.
    pub async fn metrics_prometheus(self: &Arc<Self>, service: &str, env: &str) -> Result<String> {
        let (svc, _) = self.service_env(service, env).await?;
        // The last finished minute once it's stored (the meters are written every 10 s).
        let now = code_sql::now_ms();
        let minute = now / 60_000 - if now % 60_000 >= 15_000 { 1 } else { 2 };
        let (sid, e) = (service.to_string(), env.to_string());
        let r = self.db(move |s| s.minutes(&sid, &e, minute)).await?.into_iter().find(|r| r.minute == minute).unwrap_or(store::MinuteRow { minute, ..Default::default() });
        // Label values are names and ids roll made ([a-z0-9-_]), quoted as the format wants.
        let esc = |v: &str| v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
        let labels = format!("service=\"{}\",service_id=\"{}\",environment=\"{}\"", esc(&svc.name), esc(&svc.id), esc(env));
        let mut out = String::new();
        let mut gauge = |name: &str, help: &str, value: f64, extra: &str| {
            if !out.contains(&format!("# TYPE {name} ")) {
                out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} gauge\n"));
            }
            out.push_str(&format!("{name}{{{labels}{extra}}} {value}\n"));
        };
        gauge("roll_apps_requests_per_minute", "Requests in the last finished minute.", r.requests as f64, "");
        gauge("roll_apps_errors_per_minute", "5xx answers in the last finished minute.", r.errors as f64, "");
        for (q, v) in [("0.5", r.p50_ms), ("0.95", r.p95_ms), ("0.99", r.p99_ms)] {
            gauge("roll_apps_latency_ms", "Request latency in the last finished minute, by quantile.", v, &format!(",quantile=\"{q}\""));
        }
        if r.measured() {
            gauge("roll_apps_cpu_seconds_per_minute", "CPU time its instances used in the last finished minute.", r.cpu, "");
            gauge("roll_apps_memory_bytes", "Memory its instances held.", r.memory_bytes as f64, "");
        }
        gauge("roll_apps_instances", "Instances that were up.", r.instances as f64, "");
        gauge("roll_apps_cold_starts_per_minute", "Cold starts in the last finished minute.", r.cold_starts as f64, "");
        gauge("roll_apps_cold_start_ms", "Their mean time to answer.", r.cold_start_ms, "");
        gauge("roll_apps_egress_bytes_per_minute", "Bytes answered in the last finished minute.", r.egress_bytes as f64, "");
        gauge("roll_apps_over_capacity_per_minute", "Requests in the last finished minute that found every instance busy at max_instances.", r.over_capacity as f64, "");
        Ok(out)
    }

    /// `GET …/environments/{env}/slo`: its objective (the live deployment's, else the service's)
    /// against its window: each indicator's total, failures, share and budget left, and the burn
    /// alert firing now. Minutes for the last week, hours before (an hour's latency fails whole
    /// when its slowest minute did). Null when it has none.
    pub async fn slo_report(self: &Arc<Self>, service: &str, env: &str) -> Result<Value> {
        let (svc, row) = self.service_env(service, env).await?;
        let slo = match row.active.clone() {
            Some(dep) => self.db(move |s| s.deployment(&dep)).await?.run.slo,
            None => svc.for_env(&row)?.run.slo,
        };
        let Some(slo) = slo else { return Ok(json!({ "slo": null })) };
        let now_min = code_sql::now_ms() / 60_000;
        let since = now_min - slo.window_days as i64 * 24 * 60;
        let (sid, e) = (service.to_string(), env.to_string());
        let (minutes, hours) = self.db(move |s| Ok((s.minutes(&sid, &e, since)?, s.hours(&sid, &e, since / 60)?))).await?;
        let minutes: Vec<_> = minutes.into_iter().filter(|r| r.minute < now_min).collect();
        // Hours only before the first minute kept (a rolled-up hour isn't counted twice).
        let first = minutes.first().map_or(now_min, |r| r.minute);
        // (An hour's row says its first minute: it ends 60 minutes on.)
        let hours: Vec<_> = hours.into_iter().filter(|h| h.minute + 60 <= first).collect();
        let show = |t: crate::slo::Tally| json!({ "total": t.total, "bad": t.bad, "sli": (t.total > 0).then(|| 100.0 * (t.total - t.bad) as f64 / t.total as f64), "budget_left": t.budget_left(slo.objective) });
        let avail = crate::slo::availability(&minutes);
        let avail = crate::slo::Tally { total: avail.total + crate::slo::availability(&hours).total, bad: avail.bad + crate::slo::availability(&hours).bad };
        let latency = slo.latency_ms.map(|ms| {
            let (m, h) = (crate::slo::latency(&minutes, ms, 1), crate::slo::latency(&hours, ms, 60));
            show(crate::slo::Tally { total: m.total + h.total, bad: m.bad + h.bad })
        });
        let burning = crate::slo::burning(&slo, &minutes, now_min).map(|(i, rate, w)| json!({ "indicator": i, "burn_rate": (rate * 10.0).round() / 10.0, "window": w }));
        // Each route's own objective, on its own minutes (and hours before them).
        let mut routes = Vec::new();
        for r in &slo.routes {
            let (sid, e, label) = (service.to_string(), env.to_string(), r.route().label());
            let (minutes, hours) = self.db(move |s| s.route_minutes(&sid, &e, &label, since)).await?;
            let minutes: Vec<_> = minutes.into_iter().filter(|m| m.minute < now_min).collect();
            let show = |t: crate::slo::Tally| json!({ "total": t.total, "bad": t.bad, "sli": (t.total > 0).then(|| 100.0 * (t.total - t.bad) as f64 / t.total as f64), "budget_left": t.budget_left(r.objective) });
            let (am, ah) = (crate::slo::availability(&minutes), crate::slo::availability(&hours));
            let latency = r.latency_ms.map(|ms| {
                let (m, h) = (crate::slo::latency(&minutes, ms, 1), crate::slo::latency(&hours, ms, 60));
                show(crate::slo::Tally { total: m.total + h.total, bad: m.bad + h.bad })
            });
            let burning = crate::slo::burning(&r.slo(slo.window_days), &minutes, now_min).map(|(i, rate, w)| json!({ "indicator": i, "burn_rate": (rate * 10.0).round() / 10.0, "window": w }));
            routes.push(json!({ "route": r.route, "method": r.method, "objective": r.objective, "latency_ms": r.latency_ms, "availability": show(crate::slo::Tally { total: am.total + ah.total, bad: am.bad + ah.bad }), "latency": latency, "burning": burning }));
        }
        Ok(json!({ "slo": slo, "availability": show(avail), "latency": latency, "burning": burning, "routes": routes }))
    }

    /// What a stream of `service`'s (a log follow, its change events, a shell, a tunnel) ends on:
    /// cancelled when it goes to another owner.
    fn streams_of(&self, service: &str) -> CancellationToken {
        self.streams.lock().entry(service.to_string()).or_default().clone()
    }

    /// A stream of `service`'s is about to open: what it ends on ([`Apps::streams_of`]), or a 503
    /// while the service is going to another owner and for [`STREAM_HOLD_MS`] after. rolld's gate
    /// decided who may open it before this ran, by the project the service was in then: a request
    /// let through as its old owner's, arriving just after their streams were ended, opens none.
    /// (One let through before the accept's write holds a token that the accept then cancels.)
    pub(crate) async fn open_stream(self: &Arc<Self>, service: &str) -> Result<CancellationToken> {
        let gone = self.streams_of(service);
        let sid = service.to_string();
        if self.db(move |s| s.just_transferred(&sid, STREAM_HOLD_MS)).await? {
            return Err(Error::Unavailable("the service is moving to another owner; try again in a moment".into()));
        }
        Ok(gone)
    }

    /// Every open stream of `service`'s ends ([`Apps::streams_of`]); ones opened from here on
    /// are its new owner's.
    pub(crate) fn end_streams_of(&self, service: &str) {
        if let Some(t) = self.streams.lock().remove(service) {
            t.cancel();
        }
        self.close_sessions_of(service);
    }

    /// Held by a transfer's accept from its write until what follows is done, by each later try
    /// at finishing it, and by an environment's resume: a resume never runs beside the stopping
    /// of what ran before, and two tries never stop and start the same instances.
    pub(crate) fn transfer_lock(&self, service: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.transfer_locks.lock().entry(service.to_string()).or_default().clone()
    }

    /// Pause or resume an environment (`PUT … {paused}`): at once on its owner, what runs stops;
    /// resumed, the next tick starts what it wants again.
    pub(crate) async fn set_env_paused(self: &Arc<Self>, service: &str, env: &str, on: bool) -> Result<()> {
        self.pause_env(service, env, on, None).await.map(|_| ())
    }

    /// [`Apps::set_env_paused`]. `scheduled`: its pause schedule's resume, with the schedule's
    /// mark (key, value) as it was read; it resumes only while that mark is still there
    /// ([`store::Store::resume_scheduled`]). Whether it changed.
    pub(crate) async fn pause_env(self: &Arc<Self>, service: &str, env: &str, on: bool, scheduled: Option<(&str, &str)>) -> Result<bool> {
        // A resume waits for a transfer's accept to finish, and holds off the next one.
        let lock = self.transfer_lock(service);
        let _one = if on { None } else { Some(lock.lock().await) };
        // Resumed after it came from another owner: what its accept left to do is done first,
        // and until all of it is (what ran before stopped, the tokens that named it revoked, its
        // card moved) nothing of it starts.
        if !on {
            self.settle_transfers_locked(service).await;
            let sid = service.to_string();
            if !self.db(move |s| s.unsettled_transfers(&sid)).await?.is_empty() {
                return Err(Error::Unavailable("its transfer from another owner is still being finished; try again in a moment".into()));
            }
        }
        let (sid, e) = (service.to_string(), env.to_string());
        match scheduled.map(|(k, m)| (k.to_string(), m.to_string())) {
            Some((key, mark)) => {
                if !self.db(move |s| s.resume_scheduled(&sid, &e, &key, &mark)).await? {
                    return Ok(false);
                }
            }
            None => self.db(move |s| s.set_paused(&sid, &e, on)).await?,
        }
        // Resumed: its secrets are watched again (a watch ends itself while it's paused).
        if !on {
            self.watch_secrets_of(service).await;
        }
        // At once on its owner: what runs stops, and the next tick keeps no floor; resumed,
        // the next tick (or request) starts what it wants again. Resumed with nothing loaded
        // (a service that came from another owner lands paused, torn down), its live deployment
        // is loaded now, with its project's variables as they are.
        let live = match on {
            true => self.live(service, env),
            false => match self.load_live(service, env).await {
                Ok(l) => l,
                Err(e) => {
                    self.logs.sink(format!("env:{service}/{env}"), crate::logs::Stream::System).line(format!("resumed, but its live deployment didn't load ({e}): deploy it again"));
                    self.live(service, env)
                }
            },
        };
        live.set_paused(on);
        if on {
            live.sleep().await;
            // What runs to its end (a job, a cron run) stops too: nothing of it runs.
            self.cancel_jobs(service, env);
            let runs: Vec<String> = self.running_runs.lock().iter().filter(|(_, (s, e))| s == service && e == env).map(|(id, _)| id.clone()).collect();
            for id in runs {
                if let Some(t) = self.cancels.lock().get(&id) {
                    t.cancel();
                }
            }
        } else {
            live.tick().await;
        }
        self.changed(service);
        Ok(true)
    }

    /// An environment's metrics over the last `minutes`: a point a minute for up to a week, a
    /// point an hour past that (up to 90 days: the week's minutes grouped into hours, older hours
    /// from the rollups). `step` says which, in minutes.
    pub async fn metrics(self: &Arc<Self>, service: &str, env: &str, minutes: i64) -> Result<Value> {
        self.service_env(service, env).await?;
        let minutes = minutes.clamp(5, 90 * 24 * 60);
        let step: i64 = if minutes > 7 * 24 * 60 { 60 } else { 1 };
        let now_min = code_sql::now_ms() / 60_000;
        let since = (now_min - minutes + 1) / step * step;
        let (sid, e) = (service.to_string(), env.to_string());
        let mut minute_rows = self.db(move |s| s.minutes(&sid, &e, since)).await?;
        if let Some(l) = self.lives.lock().get(&env_key(service, env))
            && let Some(cur) = l.meter.lock().current()
        {
            // (Beside what's stored of this minute: another node's part, if the service came from there within it.)
            minute_rows.push(cur);
        }
        if step > 1 {
            let (sid, e) = (service.to_string(), env.to_string());
            minute_rows.extend(self.db(move |s| s.hours(&sid, &e, since / 60)).await?);
        }
        // Each point: its counts summed, the rest their peak.
        let mut rows: HashMap<i64, store::MinuteRow> = HashMap::new();
        for r in minute_rows {
            let at = r.minute / step * step;
            let p = rows.entry(at).or_insert_with(|| store::MinuteRow { minute: at, ..Default::default() });
            p.requests += r.requests;
            p.errors += r.errors;
            p.cold_starts += r.cold_starts;
            p.egress_bytes += r.egress_bytes;
            p.over_capacity += r.over_capacity;
            p.p50_ms = p.p50_ms.max(r.p50_ms);
            p.p95_ms = p.p95_ms.max(r.p95_ms);
            p.p99_ms = p.p99_ms.max(r.p99_ms);
            p.cpu = p.cpu.max(r.cpu);
            p.memory_bytes = p.memory_bytes.max(r.memory_bytes);
            p.instances = p.instances.max(r.instances);
            p.cold_start_ms = p.cold_start_ms.max(r.cold_start_ms);
        }
        let mut out: BTreeMap<&str, Value> = BTreeMap::new();
        out.insert("step", step.into());
        let mut series: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for m in (since..=now_min).step_by(step as usize) {
            let r = rows.remove(&m).unwrap_or(store::MinuteRow { minute: m, ..Default::default() });
            let out = &mut series;
            out.entry("minutes").or_default().push(m.into());
            out.entry("requests").or_default().push(r.requests.into());
            out.entry("errors").or_default().push(r.errors.into());
            out.entry("p50_ms").or_default().push(r.p50_ms.into());
            out.entry("p95_ms").or_default().push(r.p95_ms.into());
            out.entry("p99_ms").or_default().push(r.p99_ms.into());
            // Null where instances ran and nothing could measure them.
            out.entry("cpu").or_default().push(r.measured().then_some(r.cpu).into());
            out.entry("memory_bytes").or_default().push(r.measured().then_some(r.memory_bytes).into());
            out.entry("instances").or_default().push(r.instances.into());
            out.entry("cold_starts").or_default().push(r.cold_starts.into());
            out.entry("cold_start_ms").or_default().push(r.cold_start_ms.into());
            out.entry("egress_bytes").or_default().push(r.egress_bytes.into());
            out.entry("over_capacity").or_default().push(r.over_capacity.into());
        }
        out.extend(series.into_iter().map(|(k, v)| (k, Value::Array(v))));
        // Each instance's own last hour (on its owner, from the reaper's samples).
        let live = self.lives.lock().get(&env_key(service, env)).cloned();
        let by_instance = live.map(|l| l.by_instance()).unwrap_or_default();
        out.insert("by_instance", serde_json::to_value(by_instance).expect("JSON"));
        // Its volume over time (Railway's and Render's disk charts), hourly, with when it'd be
        // full at its last week's pace.
        let svc = { let sid = service.to_string(); self.db(move |s| s.service(&sid)).await? };
        if let Some(vol) = svc.run.volume.as_ref() {
            let (sid, e, from) = (service.to_string(), env.to_string(), (now_min - minutes.max(7 * 24 * 60)) / 60);
            let points = self.db(move |s| s.volume_hours(&sid, &e, from)).await?;
            let size = vol.size_gb as u64 * (1 << 30);
            let full_in_days = volume_full_in_days(&points, size, now_min / 60);
            let shown: Vec<Value> = points.iter().filter(|(h, _)| *h * 60 >= since).map(|(h, b)| json!({ "hour": h, "bytes": b })).collect();
            out.insert("volume", json!({ "size_gb": vol.size_gb, "points": shown, "full_in_days": full_in_days }));
        }
        Ok(serde_json::to_value(out).expect("JSON"))
    }

    pub async fn usage(self: &Arc<Self>, service: &str, env: Option<&str>, days: i64) -> Result<Value> {
        let days = days.clamp(1, 93);
        let now_h = code_sql::now_ms() / 3_600_000;
        let today = now_h / 24;
        let since = (today - days + 1) * 24;
        let (sid, e) = (service.to_string(), env.map(str::to_string));
        let rows = self.db(move |s| s.usage(&sid, e.as_deref(), since)).await?;
        let mut by_day: BTreeMap<i64, store::UsageAdd> = BTreeMap::new();
        for (hour, u) in rows {
            let d = by_day.entry(hour / 24).or_default();
            d.cpu_seconds += u.cpu_seconds;
            d.gb_seconds += u.gb_seconds;
            d.requests += u.requests;
            d.egress_bytes += u.egress_bytes;
            d.build_seconds += u.build_seconds;
            d.stored_gb_hours += u.stored_gb_hours;
        }
        let p = self.cfg.prices;
        let mut total = 0.0;
        let days: Vec<Value> = ((today - days + 1)..=today)
            .map(|d| {
                let u = by_day.remove(&d).unwrap_or_default();
                let usd = p.cost(&u);
                total += usd;
                json!({ "day": d, "cpu_seconds": u.cpu_seconds, "gb_seconds": u.gb_seconds, "requests": u.requests, "egress_bytes": u.egress_bytes, "build_seconds": u.build_seconds, "stored_gb_hours": u.stored_gb_hours, "usd": usd })
            })
            .collect();
        Ok(json!({ "days": days, "total_usd": total }))
    }

    /// Write every environment's finished minutes (and, when `all`, the current ones), and all that those have counted whose service
    /// left this node.
    pub async fn flush_meters(self: &Arc<Self>, all: bool) {
        let one = self.flushing.lock().await;
        let now = code_sql::now_ms();
        for l in self.lives() {
            self.write_meters(&l, now, all, true).await;
        }
        let left = std::mem::take(&mut *self.left.lock());
        for l in left {
            // Asked before its counters are taken: whoever lets go of it in between has counted first.
            let nobody_counts = Arc::strong_count(&l) == 1;
            // (Not to drains: they keep a minute's first document, and the new owner's comes.)
            self.write_meters(&l, now, true, false).await;
            if !nobody_counts {
                self.left.lock().push(l);
            }
        }
        drop(one);
        self.logs.flush().await;
    }

    /// What `l` counted, taken out of it and then written: once, or not at all if that fails.
    async fn write_meters(self: &Arc<Self>, l: &EnvLive, now: i64, all: bool, drains: bool) {
        let minutes = l.meter.lock().take(now, all);
        let routes = l.route_meter.lock().take(now, all);
        let traffic = l.flows.lock().take(now, all);
        if minutes.is_empty() && routes.is_empty() && traffic.is_empty() {
            return;
        }
        // The same minutes to search drains that take metrics, for a service of a project that has one.
        if drains && !minutes.is_empty() && self.drain_minutes_for.lock().contains(&l.service) {
            let rows: Vec<store::MinuteRow> = minutes.iter().map(|m| m.row()).collect();
            let instances = rows.iter().flat_map(|r| l.instance_minute(r.minute).into_iter().map(|(name, deployment, cores, memory)| drains::InstanceMinute { minute: r.minute, name, deployment, cores, memory })).collect();
            self.drain_minutes(drains::MinuteBatch { service: l.service.clone(), environment: l.env.clone(), rows, instances });
        }
        let (svc, env) = (l.service.clone(), l.env.clone());
        let _ = self
            .db(move |s| {
                s.add_minutes(&svc, &env, &minutes.iter().map(|m| m.row()).collect::<Vec<_>>())?;
                s.put_route_minutes(&svc, &env, &routes)?;
                s.put_traffic_minutes(&svc, &env, &traffic)?;
                for m in &minutes {
                    s.add_usage(&svc, &env, m.minute / 60, &m.usage())?;
                }
                Ok(())
            })
            .await;
    }

    pub fn overview(&self) -> Value {
        json!({ "runtime": self.deps.runtime.name(), "node": self.deps.runtime.node(), "domain": self.cfg.domain, "prices": self.cfg.prices, "secrets": self.deps.secrets.name() })
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.stop.clone()
    }
}

impl ResolvedVars {
    /// The variables that decide whether a deployment is stale (not roll's per-deployment ones:
    /// a new commit is a new deployment already).
    fn vars_for_hash(&self) -> Vec<(String, String)> {
        self.vars
            .iter()
            // `ROLL_AWAKE_URL` is roll's own on every web service: its arrival isn't a change of
            // the service's to deploy (each deployment gets it).
            .filter(|(k, _)| !matches!(k.as_str(), "ROLL_DEPLOYMENT" | "ROLL_GIT_COMMIT" | "ROLL_GIT_BRANCH" | "ROLL_GIT_TAG" | "ROLL_GIT_DIRTY" | "ROLL_AWAKE_URL"))
            // roll's `WEB_CONCURRENCY` follows `cpu` and `memory_mb`, settings a deploy already says;
            // the service's own value is a change like any.
            .filter(|(k, _)| !(k == "WEB_CONCURRENCY" && self.sources.get(k.as_str()).copied() == Some("roll")))
            // A Postgres link's parts follow its URL, which is hashed.
            .filter(|(k, _)| !self.derived.contains(k))
            // A placeholder is new random text each time it's made: its binding decides.
            .map(|(k, v)| (k.clone(), self.placeholders.get(k).map(|b| format!("placeholder:{b}")).or_else(|| self.ref_texts.get(k).cloned()).unwrap_or_else(|| v.clone())))
            .collect()
    }
}

/// An apex (`example.com`, `example.co.uk`) can't hold a CNAME: it proves itself with the TXT
/// challenge. Anything deeper is a CNAME.
fn record_for(host: &str) -> &'static str {
    if crate::model::is_apex(host) { "txt" } else { "cname" }
}

pub fn volume_name(service: &str, env: &str) -> String {
    format!("roll-apps-vol-{}-{env}", service.strip_prefix("svc_").unwrap_or(service))
}

/// The most variables an environment keeps as files.
pub const MAX_FILES: usize = 20;

/// A path a variable may be written to in an instance: absolute, at most 256 characters, no `..`
/// or empty segment, no control character, not in the system's own trees (`/proc`, `/sys`,
/// `/dev`), and not a folder.
pub fn check_file_path(p: &str) -> Result<String> {
    let bad = || Error::BadRequest(format!("{p:?} isn't a path a file can go to (absolute, e.g. /etc/secrets/key.json; not under /proc, /sys or /dev)"));
    let segs: Vec<&str> = p.split('/').skip(1).collect();
    if !p.starts_with('/') || p.len() > 256 || p.ends_with('/') || p.chars().any(char::is_control) || segs.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return Err(bad());
    }
    if matches!(segs.first(), Some(&("proc" | "sys" | "dev"))) {
        return Err(bad());
    }
    Ok(p.to_string())
}

pub fn network_name(project: &str, env: &str) -> String {
    format!("roll-apps-net-{}-{env}", project.strip_prefix("prj_").unwrap_or(project))
}

/// The project environment's network with no route out (its services with `egress` `roll`):
/// they reach each other there, and the open ones on [`network_name`]. Its `.` is a character no
/// environment's name has, so it's never another environment's open network.
pub fn closed_network_name(project: &str, env: &str) -> String {
    format!("roll-apps-closed-{}.{env}", project.strip_prefix("prj_").unwrap_or(project))
}

/// A view's own network ([`crate::views`]), one per view (by its deployment): closed, holding
/// its instance and its links' relays to roll's databases and nothing else of the preview's, so
/// a flows run on copies reaches no live service and no live service reaches it.
pub fn view_network_name(deployment: &str) -> String {
    format!("roll-apps-view-{}", deployment.strip_prefix("dep_").unwrap_or(deployment))
}

/// A free spot on a project's canvas for a new card (the same grid the dashboard uses).
fn free_spot(ws: &roll_workspace::Workspace, project: &str) -> (f64, f64) {
    let taken: Vec<(f64, f64)> = ws.get(roll_workspace::Scope::All, project).map(|p| p.resources.iter().map(|r| (r.x, r.y)).collect()).unwrap_or_default();
    let (w, h) = (208.0, 96.0);
    for row in 0..50 {
        for col in 0..3 {
            let (x, y) = (48.0 + col as f64 * (w + 56.0), 48.0 + row as f64 * (h + 44.0));
            if taken.iter().all(|(tx, ty)| (tx - x).abs() >= w + 16.0 || (ty - y).abs() >= h + 24.0) {
                return (x, y);
            }
        }
    }
    (48.0, 48.0)
}

/// `owner` and `repo` of a Git URL on `host` (`https://github.com/owner/repo[.git]`), if it's one.
fn github_repo(url: &str, host: &str) -> Option<(String, String)> {
    if git_host(url)?.as_str() != host {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    let path = u.path().trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    (!owner.is_empty() && !repo.is_empty() && !repo.contains('/')).then(|| (owner.to_string(), repo.to_string()))
}

/// A Git URL's repository, to compare: its host and path, without a trailing `/` or `.git`.
fn git_repo(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let path = u.path().trim_end_matches('/');
    Some(format!("{}{}", git_host(url)?, path.strip_suffix(".git").unwrap_or(path)))
}

/// A Git URL's host, lowercase (with its port when it names one): where its login is sent.
fn git_host(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

/// A link's options from its body (roll secrets' link options): a search link's `indices` (its
/// key's index names or patterns, `tenant-*`) and `access` (`read`, or `append`: create documents
/// on exact names only; none: read and write documents). Search's provider checks them again.
/// Who asks for a write into a service's folder, as a refusal is kept: the token's grant, else the
/// person, else the operator.
fn caller_of(who: integrations::Asker<'_>) -> String {
    who.grant.map(|g| g.id.to_string()).or_else(|| who.user.map(|u| u.user.clone())).unwrap_or_else(|| "operator".to_string())
}

/// A link's keys refused to anyone's deploy ([`crate::store::LinkKeys::refused`]): their change
/// request ended unapplied.
const ANYONE: &str = "*";

/// One link's keys to write into an environment's folder ([`Apps::link_plan`]).
struct LinkPlan {
    kind: LinkKind,
    r#ref: String,
    /// Every name the link puts there (with its prefix).
    names: Vec<String>,
    /// Of them, those that aren't there yet.
    write: Vec<integrations::FolderVar>,
    /// Names it wrote before under a prefix it no longer has.
    stale: Vec<String>,
    /// What it wrote so far.
    rec: crate::store::LinkKeys,
}

/// The roll secrets provider field a live link's variable reads (docs/apps/links-in-secrets.md).
fn link_field(kind: LinkKind, name: &str) -> Option<&'static str> {
    match (kind, name) {
        (LinkKind::Postgres, "DATABASE_URL") | (LinkKind::Redis, "REDIS_URL") => Some("url"),
        (LinkKind::Redis, "REDIS_REST_URL") => Some("rest_url"),
        (LinkKind::Redis, "REDIS_REST_TOKEN") => Some("rest_token"),
        _ => None,
    }
}

fn link_options(kind: LinkKind, body: &Value) -> Result<integrations::LinkOptions> {
    let mut out = integrations::LinkOptions::new();
    let (indices, access) = (body.get("indices").filter(|v| !v.is_null()), body.get("access").filter(|v| !v.is_null()));
    if kind != LinkKind::Search {
        return match indices.or(access) {
            Some(_) => Err(Error::BadRequest("indices and access are a search link's".into())),
            None => Ok(out),
        };
    }
    if let Some(v) = indices {
        let list: Vec<String> = v.as_array().filter(|a| !a.is_empty() && a.len() <= 50).ok_or_else(|| Error::BadRequest("indices is 1–50 index names or patterns".into()))?.iter().map(|i| i.as_str().unwrap_or_default().to_string()).collect();
        if let Some(bad) = list.iter().find(|i| i.is_empty() || i.len() > 255 || i.starts_with(['-', '_', '+']) || !i.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-' | '*' | '+'))) {
            return Err(Error::BadRequest(format!("{bad:?} isn't an index name or pattern (lower case, digits, . _ - + and *)")));
        }
        out.insert("names".into(), json!(list));
    }
    match access.map(|a| a.as_str()) {
        None => {}
        Some(Some(a @ ("read" | "append"))) => {
            if a == "append" && !out.get("names").and_then(|n| n.as_array()).is_some_and(|n| n.iter().all(|i| !i.as_str().unwrap_or("*").contains('*'))) {
                return Err(Error::BadRequest("append takes exact index names (a data stream's): name them in indices, no patterns".into()));
            }
            out.insert("permission".into(), json!(a));
        }
        Some(_) => return Err(Error::BadRequest("access is read or append (none: read and write documents)".into())),
    }
    Ok(out)
}

/// When a volume growing at its last week's pace (a least-squares line through its hourly sizes)
/// would be full: in days, None while it isn't growing or with under a day of points.
fn volume_full_in_days(points: &[(i64, u64)], size: u64, now_hour: i64) -> Option<f64> {
    let week: Vec<(f64, f64)> = points.iter().filter(|(h, _)| *h > now_hour - 7 * 24).map(|(h, b)| (*h as f64, *b as f64)).collect();
    if week.len() < 24 {
        return None;
    }
    let n = week.len() as f64;
    let (mx, my) = (week.iter().map(|p| p.0).sum::<f64>() / n, week.iter().map(|p| p.1).sum::<f64>() / n);
    let slope = week.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / week.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>();
    let last = week.last()?.1;
    // Already full: now.
    if last >= size as f64 {
        return Some(0.0);
    }
    (slope.is_finite() && slope > 0.0).then(|| ((size as f64 - last) / slope / 24.0 * 10.0).round() / 10.0)
}
