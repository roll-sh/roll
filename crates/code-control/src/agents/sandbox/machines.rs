//! The machines backend: sandboxes are machines on roll's own fleet (the `machines` service,
//! `https://machines.roll.sh/v1/machines`), the hosted product. A machine runs the agent sandbox
//! image (`deploy/agent/Dockerfile`, pinned by digest) with its home disk on `/home/roll`, so it
//! boots straight into `roll agent up`. The image is the one roll's deploy published last
//! ([`PIN_KEY`] in the fleet's releases, read again every minute), else `ROLL_MACHINES_IMAGE`. Its size's tier says what it runs as:
//! `shared` (gVisor) or `vm` (a microVM with its own kernel, where Docker runs natively).
//!
//! - The machine's `env` carries the machine token and the owner's provider env (write-only: the
//!   service never returns it); `metadata.roll_sandbox` names roll's sandbox, so a create whose
//!   answer was lost is found again (`GET /v1/machines?metadata.roll_sandbox=<id>`).
//! - Sleeping is the service's own (`POST …/sleep`: a memory checkpoint that wakes in about
//!   200 ms); a start wakes it. A start that changes the env (`start_with`: copied secrets read
//!   again, or taken out) sends only that change (`env_change`, merged into what the machine was
//!   made with). The service drops a sleeping machine's old checkpoint before booting, so the
//!   change reaches a fresh boot and never a memory checkpoint that still holds the old values.
//! - Every machine is in a billing account (`account`: the sandbox's namespace's, [`super::billing`]),
//!   held to that account's plan at machines and billed to it by roll billing. A move is
//!   `PUT …/account`. The service's plan refusals (429 `limit_reached`/`rate_limited`, 403
//!   `size_not_allowed`/`account_suspended`, 402) come back as [`BackendError::Limited`], naming
//!   the limit.
//! - No money here: what an hour of a size shows as is roll billing's list price
//!   (`roll_billing::machines::Prices`): compute and disk while it runs, the disk alone while it
//!   sleeps or is stopped, with no markup. There are no regions to pick: the service places them.
//!
//! Every call has timeouts, follows no redirects and reads at most a bounded body. The API key is
//! sent as a bearer token and never logged, returned or put in an error (`Debug` leaves it out).

use super::{BackendError, BackendImage, BackendState, Disk, EnvChange, HourlyCost, PlanLimit, ROLL_ACCOUNT, SandboxBackend, SandboxSpec, Seen, Size, Tagged, Tier};
use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Bodies read from the service at most: one machine, or the list of them.
const MAX_BODY: usize = 1 << 20;
const MAX_LIST_BODY: usize = 16 << 20;

/// Where a sandbox's disk is mounted: the image user's home.
pub const HOME: &str = "/home/roll";
/// The uid of the image's `roll` (deploy/agent/Dockerfile; a test reads it there), which the daemon
/// drops to from root and which owns the home disk of a two-user sandbox.
const ROLL_UID: u32 = 10_001;

/// How many times a call refused by the service's request rate waits and is asked again, and the
/// longest one wait.
const RATE_WAITS: usize = 4;
const RATE_WAIT_MAX: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct MachinesConfig {
    /// `ROLL_MACHINES_API_KEY` (`mk_…`), a tenant key of the machines service.
    pub api_key: String,
    /// `ROLL_MACHINES_URL` (`https://machines.roll.sh`; tests point it at a mock).
    pub url: String,
    /// `ROLL_MACHINES_IMAGE`: the agent sandbox image, `registry/repo@sha256:<64 hex>`, until
    /// roll's deploy publishes a newer one ([`MachinesConfig::image_from`]).
    pub image: String,
    /// Where roll's deploy publishes the current image ([`PIN_KEY`] there): `s3://<bucket>[/<prefix>]`
    /// or a directory (`ROLL_MACHINES_IMAGE_FROM`, else the fleet's releases, `ROLL_SWAP_SOURCE`).
    /// `None`: `image` alone.
    pub image_from: Option<String>,
    pub timeout: Duration,
    pub purpose: Purpose,
}

/// What a tenant's machines are for: each kind is told from the others by its own tag, and boots
/// its own image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Purpose {
    #[default]
    Sandboxes,
    /// roll CI's checks (`ci_runners::hosted`).
    Checks,
    /// GitHub Actions jobs (`ci_runners::actions`).
    Actions,
}

impl Purpose {
    /// The metadata key that carries roll's own id of a machine.
    fn tag(self) -> &'static str {
        match self {
            Purpose::Sandboxes => "roll_sandbox",
            Purpose::Checks => "roll_ci_machine",
            Purpose::Actions => "roll_ci_actions",
        }
    }

    fn pin_key(self) -> &'static str {
        match self {
            Purpose::Sandboxes => PIN_KEY,
            Purpose::Checks => CI_PIN_KEY,
            Purpose::Actions => ACTIONS_PIN_KEY,
        }
    }

    /// Where its image has the home disk.
    fn home(self) -> &'static str {
        match self {
            Purpose::Sandboxes | Purpose::Checks => HOME,
            Purpose::Actions => "/home/runner",
        }
    }
}

impl MachinesConfig {
    /// Refuses an image that isn't pinned by digest: every machine of a sandbox must boot the
    /// same bytes, whatever a tag points at later.
    pub fn new(api_key: String, image: String) -> anyhow::Result<MachinesConfig> {
        check_image(&image)?;
        Ok(MachinesConfig { api_key, url: "https://machines.roll.sh".into(), image, image_from: None, timeout: Duration::from_secs(30), purpose: Purpose::Sandboxes })
    }
}

impl std::fmt::Debug for MachinesConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachinesConfig").field("url", &self.url).field("image", &self.image).field("image_from", &self.image_from).finish_non_exhaustive()
    }
}

/// `registry/repo@sha256:<64 lowercase hex>`.
pub fn check_image(image: &str) -> anyhow::Result<()> {
    let (name, digest) = image.split_once("@sha256:").ok_or_else(|| anyhow::anyhow!("{image:?} isn't pinned by digest (registry/repo@sha256:…)"))?;
    let hex = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let name_ok = name.contains('/') && !name.is_empty() && !name.contains(char::is_whitespace) && !name.contains('@');
    if image.len() > 512 || !(hex && name_ok) {
        anyhow::bail!("{image:?} isn't registry/repo@sha256:<64 hex digits>");
    }
    Ok(())
}

/// The object `.github/workflows/agent-image.yml` writes after it pushed the image:
/// `{"image": "<registry/repo>@sha256:<64 hex>", "commit": …, "inputs": …}`. Only roll's deploy
/// role writes under `releases/` (the data bucket's policy denies the nodes).
pub const PIN_KEY: &str = "releases/agent-image.json";
/// The same for the image of roll CI's machines (`deploy/ci-runner/Dockerfile`).
pub const CI_PIN_KEY: &str = "releases/ci-runner-image.json";
/// And of the machines of GitHub jobs (its `actions` target).
pub const ACTIONS_PIN_KEY: &str = "releases/ci-actions-image.json";

/// What new sandboxes boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub image: String,
    /// The image runs its daemon and its agents as two users when it's started as root
    /// (`"layout": "two-users"`, its `sh.roll.agent.layout` label as published). Unsaid is `false`.
    pub two_users: bool,
}

/// The image sandboxes boot, from what's published at [`PIN_KEY`] (`None`: nothing is) and
/// `configured` (`ROLL_MACHINES_IMAGE`): the published one, else the configured one. A published
/// image must be pinned by digest and in the configured image's repository (a pin moves the
/// digest; another registry is a stack change). `Err`: what's published is unusable, and the
/// caller keeps the image it has.
pub fn pinned_image(configured: &str, published: Option<&[u8]>) -> Result<Pinned, String> {
    let Some(bytes) = published else { return Ok(Pinned { image: configured.to_string(), two_users: false }) };
    let pin: Value = serde_json::from_slice(bytes).map_err(|e| format!("{PIN_KEY} isn't JSON: {e}"))?;
    let image = pin["image"].as_str().ok_or_else(|| format!("{PIN_KEY} names no image"))?;
    check_image(image).map_err(|e| format!("{PIN_KEY}: {e}"))?;
    let repo = |i: &str| i.split_once("@sha256:").map(|(r, _)| r.to_string());
    if repo(image) != repo(configured) {
        return Err(format!("{PIN_KEY} names {image}, outside ROLL_MACHINES_IMAGE's repository"));
    }
    Ok(Pinned { image: image.to_string(), two_users: pin["layout"] == "two-users" })
}

/// The releases source `spec` (`s3://<bucket>[/<prefix>]`, or a directory), as rolld's supervisor
/// reads it.
fn releases(spec: &str) -> anyhow::Result<pg_storage::Objects> {
    let config = match spec.strip_prefix("s3://") {
        Some(rest) => {
            let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
            let prefix = prefix.trim_matches('/');
            pg_storage::StorageConfig::S3 {
                bucket: bucket.to_string(),
                region: std::env::var("AWS_REGION").ok().filter(|r| !r.is_empty()),
                endpoint: None,
                prefix: (!prefix.is_empty()).then(|| prefix.to_string()),
            }
        }
        None => pg_storage::StorageConfig::Local(spec.into()),
    };
    pg_storage::Objects::new(&config)
}

/// An hour of `size` at roll billing's list prices: running (compute and disk) and asleep or
/// stopped (the disk alone).
pub fn list_price(size: &Size) -> HourlyCost {
    let prices = roll_billing::machines::Prices::default();
    let s = roll_billing::machines::Size { vm: size.tier == Tier::Vm, vcpus: size.cpu, memory_mb: size.memory_gb as u64 * 1024, disk_gb: size.disk_gb };
    HourlyCost { running: prices.hour(s, true), stopped: prices.hour(s, false) }
}

pub struct Machines {
    config: MachinesConfig,
    http: reqwest::Client,
    /// What new machines boot and updates move to ([`pinned_image`]), read again by
    /// [`SandboxBackend::refresh_image`].
    image: RwLock<Pinned>,
    /// The service answered a create without saying it starts the image's own users: it's older
    /// than that, and none is asked of it again (its machines are one user's, and a bot would be
    /// moved to another new sandbox on every turn).
    one_user_service: AtomicBool,
    /// A server that's up starts copies ([`SandboxBackend::refresh_features`]).
    copies: AtomicBool,
    /// [`MachinesConfig::image_from`], opened.
    published: Option<pg_storage::Objects>,
}

/// What a call answered: the status, the JSON body (`Null` when empty or not JSON) and
/// `Retry-After` (whole seconds).
struct Answer {
    status: StatusCode,
    body: Value,
    retry_after: Option<u64>,
}

impl Answer {
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("")
    }

    /// The service's code and message, never anything of ours.
    fn describe(&self) -> String {
        let message: String = self.body["error"]["message"].as_str().unwrap_or("").chars().take(300).collect();
        match (self.code(), message.is_empty()) {
            ("", _) => format!("machines answered {}", self.status),
            (code, true) => format!("machines: {code}"),
            (code, false) => format!("machines: {code}: {message}"),
        }
    }

    /// The account's plan refusing it, naming the limit (`error.limit`): 429 `limit_reached`, 429
    /// `rate_limited` of the account's create quotas (the tenant's own request rate names no
    /// limit: it's roll's, not the plan's), 403 `size_not_allowed` and `account_suspended`, and
    /// any 402.
    fn plan_limit(&self) -> Option<PlanLimit> {
        let limit = self.body["error"]["limit"].as_str().filter(|l| !l.is_empty() && l.len() <= 64).map(str::to_string);
        let plan = match (self.status.as_u16(), self.code()) {
            (429, "limit_reached") | (403, "size_not_allowed" | "account_suspended") | (402, _) => true,
            (429, "rate_limited") => limit.is_some(),
            _ => false,
        };
        let code = match self.code() {
            "" => "payment_required",
            c => c,
        };
        plan.then(|| PlanLimit { code: code.chars().take(64).collect(), limit, account: None, retry_after: (self.status == StatusCode::TOO_MANY_REQUESTS).then_some(self.retry_after).flatten() })
    }

    /// A plan's refusal is [`BackendError::Limited`] (a 429 tried again; a 403 or 402 not). Else
    /// worth retrying: no host with room (`no_capacity`), its side failing (5xx), a state in
    /// transition (409 `invalid_state`), rate limits. A refusal (400 `invalid_spec`, 401, 403) isn't.
    fn error(&self) -> BackendError {
        if let Some(l) = self.plan_limit() {
            let message = format!("{} ({})", l.describe(), self.describe());
            return BackendError::Limited(l, message);
        }
        match self.status {
            _ if self.code() == "no_capacity" => BackendError::NoRoom(self.describe()),
            StatusCode::UNAUTHORIZED => BackendError::Permanent("machines refused roll's API key (ROLL_MACHINES_API_KEY)".into()),
            s if s.is_server_error() || s == StatusCode::CONFLICT || s == StatusCode::TOO_MANY_REQUESTS => BackendError::Transient(self.describe()),
            _ => BackendError::Permanent(self.describe()),
        }
    }
}

/// Machine ids are short lowercase alphanumerics and `_` (`m_…`); anything else isn't put in a path.
fn check_id(id: &str) -> Result<&str, BackendError> {
    if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
        Ok(id)
    } else {
        Err(BackendError::Permanent(format!("{id:?} isn't a machine id")))
    }
}

/// A call to machines, which a log line names if it took long, also when nobody waits for it any more.
struct Slow {
    call: String,
    began: std::time::Instant,
}

impl Drop for Slow {
    fn drop(&mut self) {
        let took = self.began.elapsed();
        if took > Duration::from_secs(5) {
            tracing::info!(call = %self.call, ms = took.as_millis() as u64, "a call to machines took long");
        }
    }
}

/// `/v1/machines/{id}/sleep`, whichever machine it is.
fn without_id(path: &str) -> String {
    let of_one = path.starts_with("/v1/machines/");
    path.split('/').enumerate().map(|(i, part)| if of_one && i == 3 { "{id}" } else { part }).collect::<Vec<_>>().join("/")
}

/// A machine as roll sees it. While its `desired` and `state` disagree (asked to run but still
/// stopped or asleep, asked to stop or sleep but still running) it's on its way: `Busy`; or
/// `Waiting`, when machines says no host could take it (it may leave it at that until it's asked again).
pub fn state_of(machine: &Value) -> BackendState {
    let desired = machine["desired"].as_str().unwrap_or("");
    match machine["state"].as_str().unwrap_or("") {
        "creating" => BackendState::Creating,
        "running" if matches!(desired, "stopped" | "sleeping") => BackendState::Busy,
        "running" => BackendState::Running,
        "sleeping" | "released" | "stopped" if desired == "running" => match machine["error"]["code"].as_str() {
            Some(code @ ("no_capacity" | "adopt_failed")) => {
                let why = machine["error"]["message"].as_str().unwrap_or_default();
                BackendState::Waiting { full: code == "no_capacity", why: format!("machines: {code}: {}", why.chars().take(300).collect::<String>()) }
            }
            _ => BackendState::Busy,
        },
        "sleeping" | "released" => BackendState::Sleeping,
        "stopped" if machine["released"] == true || matches!(desired, "sleeping" | "released") => BackendState::Sleeping,
        "stopped" => BackendState::Stopped,
        "unreachable" => BackendState::Busy,
        "failed" => {
            let why = machine["error"]["message"].as_str().unwrap_or("the machine failed");
            BackendState::Failed(format!("machines: {}", why.chars().take(300).collect::<String>()))
        }
        "deleting" => BackendState::Gone,
        other => BackendState::Failed(format!("machines reports an unknown state {other:?}")),
    }
}

fn image_of(machine: &Value) -> Result<BackendImage, BackendError> {
    let name = machine["image"].as_str().ok_or_else(|| BackendError::Transient("machines returned no image".into()))?;
    Ok(BackendImage { name: name.into(), pending: machine["image_pending"] == true })
}

/// `None` from a service that can't grow one.
fn disk_of(machine: &Value) -> Option<Disk> {
    let gb = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
    Some(Disk { gb: gb(&machine["size"]["disk_gb"])?, max_gb: gb(&machine["disk_max_gb"])? })
}

/// Being deleted, or asked to be: not roll's to adopt or sweep any more.
fn going(machine: &Value) -> bool {
    machine["state"] == "deleting" || machine["desired"] == "deleted"
}

impl Machines {
    pub fn new(config: MachinesConfig) -> anyhow::Result<Machines> {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).build()?;
        let published = config.image_from.as_deref().map(releases).transpose()?;
        let image = RwLock::new(Pinned { image: config.image.clone(), two_users: false });
        Ok(Machines { image, one_user_service: AtomicBool::new(false), copies: AtomicBool::new(false), config, http, published })
    }

    fn current(&self) -> String {
        self.image.read().unwrap_or_else(|e| e.into_inner()).image.clone()
    }

    /// A call, asked again after a pause when roll went over its own request rate: the service
    /// refuses those before it does anything, and a look at every sandbox can go over it. A plan's
    /// limit isn't waited for here ([`Answer::plan_limit`]).
    async fn call(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>, cap: usize) -> Result<Answer, BackendError> {
        for _ in 0..RATE_WAITS {
            let a = self.call_once(method.clone(), path, query, body, cap).await?;
            if a.status != StatusCode::TOO_MANY_REQUESTS || a.code() != "rate_limited" || a.plan_limit().is_some() {
                return Ok(a);
            }
            tokio::time::sleep(Duration::from_secs(a.retry_after.unwrap_or(1)).clamp(Duration::from_millis(200), RATE_WAIT_MAX)).await;
        }
        self.call_once(method, path, query, body, cap).await
    }

    async fn call_once(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>, cap: usize) -> Result<Answer, BackendError> {
        let _slow = Slow { call: format!("{method} {}", without_id(path)), began: std::time::Instant::now() };
        let mut url = format!("{}{path}", self.config.url.trim_end_matches('/'));
        if !query.is_empty() {
            url.push('?');
            url.push_str(&url::form_urlencoded::Serializer::new(String::new()).extend_pairs(query).finish());
        }
        let mut req = self.http.request(method, &url).bearer_auth(&self.config.api_key).timeout(self.config.timeout).header("accept", "application/json");
        if let Some(b) = body {
            req = req.json(b);
        }
        // reqwest's errors name the URL, never headers: the key stays out of them.
        let mut resp = req.send().await.map_err(|e| BackendError::Transient(format!("machines is unreachable: {}", e.without_url())))?;
        let status = resp.status();
        let retry_after = resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
        let mut bytes = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    if bytes.len() + c.len() > cap {
                        return Err(BackendError::Transient(format!("machines answered more than {cap} bytes")));
                    }
                    bytes.extend_from_slice(&c);
                }
                Ok(None) => break,
                Err(e) => return Err(BackendError::Transient(format!("reading machines' answer: {}", e.without_url()))),
            }
        }
        Ok(Answer { status, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null), retry_after })
    }

    /// The tenant's machines (those tagged with `sandbox`, or every one).
    async fn machines(&self, sandbox: Option<&str>) -> Result<Vec<Value>, BackendError> {
        let tag = format!("metadata.{}", self.config.purpose.tag());
        let query: Vec<(&str, &str)> = sandbox.map(|s| (tag.as_str(), s)).into_iter().collect();
        let mut a = self.call(Method::GET, "/v1/machines", &query, None, MAX_LIST_BODY).await?;
        if !a.status.is_success() {
            return Err(a.error());
        }
        match a.body.get_mut("machines").map(Value::take) {
            Some(Value::Array(machines)) => Ok(machines),
            _ => Err(BackendError::Transient("machines' list has no machines".into())),
        }
    }

    async fn list(&self, sandbox: Option<&str>) -> Result<Vec<Tagged>, BackendError> {
        let machines = self.machines(sandbox).await?;
        let mut out = Vec::new();
        for m in &machines {
            let (Some(tag), Some(id)) = (m["metadata"][self.config.purpose.tag()].as_str(), m["id"].as_str()) else { continue };
            if !going(m) && sandbox.is_none_or(|s| s == tag) {
                out.push(Tagged { backend_id: check_id(id)?.to_string(), sandbox_id: tag.to_string() });
            }
        }
        Ok(out)
    }

    async fn get(&self, id: &str) -> Result<Option<Value>, BackendError> {
        let a = self.call(Method::GET, &format!("/v1/machines/{}", check_id(id)?), &[], None, MAX_BODY).await?;
        match a.status {
            s if s.is_success() => Ok(Some(a.body)),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(a.error()),
        }
    }

    async fn action(&self, id: &str, action: &str, body: &Value) -> Result<(), BackendError> {
        let a = self.call(Method::POST, &format!("/v1/machines/{}/{action}", check_id(id)?), &[], Some(body), MAX_BODY).await?;
        match a.status {
            s if s.is_success() => Ok(()),
            StatusCode::NOT_FOUND => Err(BackendError::Permanent(format!("machines has no machine {id}"))),
            _ => Err(a.error()),
        }
    }
}

#[async_trait]
impl SandboxBackend for Machines {
    fn name(&self) -> &'static str {
        "machines"
    }

    /// Roll billing's list price.
    fn hourly_cost(&self, size: &Size) -> HourlyCost {
        list_price(size)
    }

    fn copies(&self) -> bool {
        self.copies.load(Ordering::Relaxed)
    }

    fn bills_accounts(&self) -> bool {
        true
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        if let Some(id) = self.find(&spec.id).await? {
            return Ok(id);
        }
        self.create_missing(spec).await
    }

    async fn create_missing(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        let account = if spec.account.is_empty() { ROLL_ACCOUNT } else { spec.account.as_str() };
        roll_billing::machines::check_account(account).map_err(|e| BackendError::Permanent(e.message))?;
        // A copy takes everything but its image from the machine it's of, its account too (the
        // reconciler moves it to its own), and its env under this one.
        if let Some(source) = &spec.copy_of {
            let mut change = EnvChange { set: spec.env.clone(), unset: spec.unset.clone() };
            change.scrub();
            let body = json!({ "env_change": { "set": change.set, "unset": change.unset }, "image": self.current(), "metadata": { self.config.purpose.tag(): spec.id } });
            let a = self.call(Method::POST, &format!("/v1/machines/{}/copy", check_id(source)?), &[], Some(&body), MAX_BODY).await?;
            return match a.status {
                s if s.is_success() => {
                    let id = a.body["id"].as_str().ok_or_else(|| BackendError::Transient("machines' copy answer has no machine id".into()))?;
                    Ok(check_id(id)?.to_string())
                }
                StatusCode::NOT_FOUND => Err(BackendError::Ours("The sandbox it's a copy of is gone.".into())),
                _ => Err(a.error()),
            };
        }
        let mut body = json!({
            "account": account,
            "image": self.current(),
            "size": { "vcpus": spec.size.cpu, "memory_mb": spec.size.memory_gb as u64 * 1024, "disk_gb": spec.size.disk_gb },
            "tier": spec.size.tier.as_str(),
            "env": spec.env,
            "home": self.config.purpose.home(),
            "metadata": { self.config.purpose.tag(): spec.id },
            // machined-proto's NetworkPolicy: the public internet (private, metadata and other
            // machines' addresses stay blocked whatever this says).
            "network": { "egress": "public" },
        });
        // Its env says it's laid out for two users: its machine starts the image as root, with only
        // what leaving root for `roll` takes, on a home disk that's `roll`'s. Any other machine
        // runs as the service's one user, with no capability.
        let two_users = spec.env.get("ROLL_AGENT_LAYOUT").is_some_and(|l| l == "two-users");
        if two_users {
            body["own_users"] = ROLL_UID.into();
        }
        // Its Docker needs a bridge, and a GitHub job its `sudo`: only servers with roll's guest
        // kernel take one. It runs on what the sandboxes on its server leave.
        let ci = self.config.purpose != Purpose::Sandboxes;
        if ci {
            body["root"] = true.into();
            body["spare"] = true.into();
        }
        let a = self.call(Method::POST, "/v1/machines", &[], Some(&body), MAX_BODY).await?;
        if !a.status.is_success() {
            return Err(a.error());
        }
        if ci && (a.body["root"] != true || a.body["spare"] != true) {
            if let Some(id) = a.body["id"].as_str() {
                self.delete(check_id(id)?).await?;
            }
            return Err(BackendError::Permanent("machines is older than roll CI's machines need (no root or spare VMs)".into()));
        }
        if two_users && a.body["own_users"] != ROLL_UID && !self.one_user_service.swap(true, Ordering::Relaxed) {
            tracing::warn!("machines doesn't start an image's own users: new sandboxes run as one user, and bots there at auto_edit");
        }
        let id = a.body["id"].as_str().ok_or_else(|| BackendError::Transient("machines' create answer has no machine id".into()))?;
        Ok(check_id(id)?.to_string())
    }

    /// One filtered list: the service matches `metadata.roll_sandbox` itself.
    async fn find(&self, sandbox_id: &str) -> Result<Option<String>, BackendError> {
        Ok(self.list(Some(sandbox_id)).await?.into_iter().next().map(|t| t.backend_id))
    }

    async fn tagged(&self) -> Result<Vec<Tagged>, BackendError> {
        self.list(None).await
    }

    async fn status(&self, backend_id: &str) -> Result<BackendState, BackendError> {
        Ok(self.inspect(backend_id).await?.state)
    }

    fn image(&self) -> Option<String> {
        Some(self.current())
    }

    /// By what the image was published as ([`Pinned::two_users`]), where the service starts it so.
    async fn two_users(&self) -> bool {
        self.image.read().unwrap_or_else(|e| e.into_inner()).two_users && !self.one_user_service.load(Ordering::Relaxed)
    }

    async fn refresh_image(&self) -> Result<bool, BackendError> {
        let Some(published) = &self.published else { return Ok(false) };
        let key = self.config.purpose.pin_key();
        let bytes = published.get(key).await.map_err(|e| BackendError::Transient(format!("reading {key} in {}: {e:#}", published.description)))?;
        let next = pinned_image(&self.config.image, bytes.as_deref()).map_err(BackendError::Permanent)?;
        let mut image = self.image.write().unwrap_or_else(|e| e.into_inner());
        if *image == next {
            return Ok(false);
        }
        *image = next;
        Ok(true)
    }

    async fn refresh_features(&self) -> Result<(), BackendError> {
        let a = self.call(Method::GET, "/v1/features", &[], None, MAX_BODY).await?;
        // A service from before it says is one that can't.
        if !a.status.is_success() && a.status != StatusCode::NOT_FOUND {
            return Err(a.error());
        }
        self.copies.store(a.body["copies"] == true, Ordering::Relaxed);
        Ok(())
    }

    async fn inspect(&self, backend_id: &str) -> Result<Seen, BackendError> {
        let Some(m) = self.get(backend_id).await? else { return Ok(BackendState::Gone.into()) };
        Ok(Seen { state: state_of(&m), image: Some(image_of(&m)?), disk: disk_of(&m) })
    }

    async fn resize_disk(&self, backend_id: &str, gb: Option<u32>, max_gb: Option<u32>) -> Result<Disk, BackendError> {
        let mut body = json!({});
        if let Some(gb) = gb {
            body["disk_gb"] = gb.into();
        }
        if let Some(gb) = max_gb {
            body["disk_max_gb"] = gb.into();
        }
        let a = self.call(Method::POST, &format!("/v1/machines/{}/resize", check_id(backend_id)?), &[], Some(&body), MAX_BODY).await?;
        match a.status {
            s if s.is_success() => disk_of(&a.body).ok_or_else(|| BackendError::Transient("machines returned no disk".into())),
            // Asleep, on its way somewhere, or its server can't: roll's own words, not the service's.
            StatusCode::CONFLICT => Err(BackendError::Ours("Its disk can't get larger right now. Start the sandbox, or try again in a minute.".into())),
            StatusCode::SERVICE_UNAVAILABLE => Err(BackendError::Ours("There's no room for a disk that large right now. Try a smaller one, or again later.".into())),
            _ => Err(a.error()),
        }
    }

    async fn update_image(&self, backend_id: &str, _spec: &SandboxSpec, _running: bool) -> Result<BackendImage, BackendError> {
        let path = format!("/v1/machines/{}/image", check_id(backend_id)?);
        let a = self.call(Method::POST, &path, &[], Some(&json!({ "image": self.current() })), MAX_BODY).await?;
        match a.status {
            StatusCode::OK | StatusCode::ACCEPTED => image_of(&a.body),
            StatusCode::CONFLICT => Err(BackendError::Ours("This sandbox is being deleted.".into())),
            _ => Err(a.error()),
        }
    }

    async fn warm_images(&self) -> Result<(), BackendError> {
        const PATH: &str = "/v1/images/warm";
        let a = self.call(Method::GET, PATH, &[], None, MAX_BODY).await?;
        if !a.status.is_success() {
            return Err(a.error());
        }
        let warm = a.body["images"].as_array().ok_or_else(|| BackendError::Transient("missing warm images".into()))?;
        let current = self.current();
        let current = current.as_str();
        // On the first rollout even the oldest sandboxes have an image in the fleet's list.
        // Prefer the previous warm image when it's still used, otherwise the most recent one.
        let machines = self.machines(None).await?;
        let live = machines.iter().filter(|m| !going(m) && m["metadata"][self.config.purpose.tag()].is_string());
        // Pending views hide the image still on disk. Keep the last warm digest until
        // a host has actually booted the new one.
        let pending = live.clone().any(|m| m["image_pending"] == true);
        let older = |image: &&str| *image != current && check_image(image).is_ok();
        let previous = warm.iter().filter_map(Value::as_str).filter(older)
            .find(|image| pending || live.clone().any(|m| m["image"] == *image))
            .or_else(|| live.filter(|m| m["image"].as_str().is_some_and(|image| older(&image)))
                .max_by_key(|m| m["created_at"].as_str().unwrap_or_default())
                .and_then(|m| m["image"].as_str()));
        let mut images = vec![current];
        if let Some(image) = previous {
            images.push(image);
        }
        let a = self.call(Method::PUT, PATH, &[], Some(&json!({ "images": images })), MAX_BODY).await?;
        if !a.status.is_success() {
            return Err(a.error());
        }
        Ok(())
    }

    /// A sleeping machine wakes.
    async fn start(&self, backend_id: &str) -> Result<(), BackendError> {
        self.action(backend_id, "start", &json!({})).await
    }

    /// Start it with `change` merged into its env (only the changed keys go). A sleeping machine
    /// is stopped first by machines itself (send_env). A separate stop can race that start.
    async fn start_with(&self, backend_id: &str, _spec: &SandboxSpec, change: &EnvChange) -> Result<bool, BackendError> {
        if change.set.is_empty() && change.unset.is_empty() {
            self.start(backend_id).await?;
            return Ok(true);
        }
        let env_change = json!({ "set": change.set, "unset": change.unset });
        self.action(backend_id, "start", &json!({ "env_change": env_change })).await?;
        Ok(true)
    }

    async fn stop(&self, backend_id: &str) -> Result<(), BackendError> {
        self.action(backend_id, "stop", &json!({})).await
    }

    async fn sleep(&self, backend_id: &str) -> Result<(), BackendError> {
        self.action(backend_id, "sleep", &json!({})).await
    }

    async fn delete(&self, backend_id: &str) -> Result<(), BackendError> {
        let a = self.call(Method::DELETE, &format!("/v1/machines/{}", check_id(backend_id)?), &[], None, MAX_BODY).await?;
        match a.status {
            // Repeatable; a 404 is gone either way.
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            _ => Err(a.error()),
        }
    }

    /// `PUT /v1/machines/{id}/account`: its usage goes to `account` from now, and it stays on its
    /// host. The new account's quotas must allow it (a plan refusal otherwise).
    async fn move_account(&self, backend_id: &str, account: &str) -> Result<(), BackendError> {
        roll_billing::machines::check_account(account).map_err(|e| BackendError::Permanent(e.message))?;
        let a = self.call(Method::PUT, &format!("/v1/machines/{}/account", check_id(backend_id)?), &[], Some(&json!({ "account": account })), MAX_BODY).await?;
        match a.status {
            s if s.is_success() => Ok(()),
            StatusCode::NOT_FOUND => Err(BackendError::Permanent(format!("machines has no machine {backend_id}"))),
            _ => Err(a.error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_map_to_roll_states() {
        let s = |state: &str, desired: &str| state_of(&json!({ "state": state, "desired": desired, "error": { "code": "boot", "message": "boom" } }));
        assert_eq!(s("creating", "running"), BackendState::Creating);
        assert_eq!(s("running", "running"), BackendState::Running);
        assert_eq!(s("sleeping", "sleeping"), BackendState::Sleeping);
        assert_eq!(s("released", "sleeping"), BackendState::Sleeping);
        assert_eq!(s("stopped", "stopped"), BackendState::Stopped);
        assert_eq!(s("failed", "running"), BackendState::Failed("machines: boom".into()));
        assert_eq!(s("unreachable", "running"), BackendState::Busy);
        assert_eq!(s("deleting", "deleted"), BackendState::Gone);
        // Mid-transition: asked one thing, still the other.
        for (state, desired) in [("stopped", "running"), ("sleeping", "running"), ("running", "stopped"), ("running", "sleeping")] {
            assert_eq!(s(state, desired), BackendState::Busy, "{state} asked {desired}");
        }
        // Asked to run, and no host could take it.
        for state in ["stopped", "sleeping", "released"] {
            let full = json!({ "state": state, "desired": "running", "error": { "code": "no_capacity", "message": "no host has room" } });
            assert_eq!(state_of(&full), BackendState::Waiting { full: true, why: "machines: no_capacity: no host has room".into() }, "{state}");
        }
    }

    #[test]
    fn images_must_be_pinned_and_ids_checked() {
        let digest = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        assert!(check_image(&format!("ghcr.io/roll-sh/agent@sha256:{digest}")).is_ok());
        for bad in ["ghcr.io/roll-sh/agent:latest", "ghcr.io/roll-sh/agent", &format!("agent@sha256:{digest}"), "ghcr.io/roll-sh/agent@sha256:abc", &format!("ghcr.io/roll-sh/agent@sha256:{}", digest.to_uppercase())] {
            assert!(check_image(bad).is_err(), "{bad}");
        }
        assert!(check_id("m_0123456789abcdefghijklmnop").is_ok());
        for bad in ["", "../x", "M_1", "a/b", "a?b"] {
            assert!(check_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_slow_call_is_named_without_its_machine() {
        assert_eq!(without_id("/v1/machines/mch_1/sleep"), "/v1/machines/{id}/sleep");
        assert_eq!(without_id("/v1/machines"), "/v1/machines");
        assert_eq!(without_id("/v1/images/warm"), "/v1/images/warm");
    }

    /// The published image wins over ROLL_MACHINES_IMAGE; nothing published is the configured
    /// one again; an unusable pin keeps whatever was booting.
    #[tokio::test]
    async fn the_published_image_then_the_configured_one() {
        let (old, new) = ("public.ecr.aws/r/roll-agent@sha256:".to_string() + &"a".repeat(64), "public.ecr.aws/r/roll-agent@sha256:".to_string() + &"b".repeat(64));
        let dir = tempfile::tempdir().unwrap();
        let mut config = MachinesConfig::new("mk_x".into(), old.clone()).unwrap();
        config.image_from = Some(dir.path().to_str().unwrap().into());
        let m = Machines::new(config).unwrap();
        let publish = |body: String| {
            std::fs::create_dir_all(dir.path().join("releases")).unwrap();
            std::fs::write(dir.path().join(PIN_KEY), body).unwrap();
        };
        assert!(!m.refresh_image().await.unwrap());
        assert_eq!(m.image().unwrap(), old);
        publish(json!({ "image": new, "commit": "c" }).to_string());
        assert!(m.refresh_image().await.unwrap());
        assert_eq!(m.image().unwrap(), new);
        // Two users only when the pin says the image was published as such.
        assert!(!m.two_users().await);
        publish(json!({ "image": new, "commit": "c", "layout": "two-users" }).to_string());
        assert!(m.refresh_image().await.unwrap());
        assert!(m.two_users().await);
        for bad in [json!({ "image": "public.ecr.aws/r/roll-agent:latest" }).to_string(), json!({ "image": "ghcr.io/x/roll-agent@sha256:".to_string() + &"c".repeat(64) }).to_string(), "{".into()] {
            publish(bad.clone());
            assert!(matches!(m.refresh_image().await, Err(BackendError::Permanent(_))), "{bad}");
            assert_eq!(m.image().unwrap(), new, "{bad}");
        }
        std::fs::remove_file(dir.path().join(PIN_KEY)).unwrap();
        assert!(m.refresh_image().await.unwrap());
        assert_eq!((m.image().unwrap(), m.two_users().await), (old.clone(), false));
        // Without a source, ROLL_MACHINES_IMAGE alone.
        assert!(!Machines::new(MachinesConfig::new("mk_x".into(), old.clone()).unwrap()).unwrap().refresh_image().await.unwrap());
    }

    #[test]
    fn the_home_disk_is_the_images_own_users() {
        let dockerfile = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/agent/Dockerfile")).unwrap();
        assert!(dockerfile.contains(&format!("useradd --create-home --uid {ROLL_UID} --shell /bin/bash roll")));
    }

    #[test]
    fn errors_say_whether_to_retry() {
        let a = |status: u16, code: &str| Answer { status: StatusCode::from_u16(status).unwrap(), body: json!({ "error": { "code": code, "message": "m" } }), retry_after: None };
        assert!(matches!(a(503, "no_capacity").error(), BackendError::NoRoom(_)));
        for (status, code) in [(409, "invalid_state"), (500, "internal"), (502, ""), (429, "rate_limited")] {
            assert!(matches!(a(status, code).error(), BackendError::Transient(_)), "{status}");
        }
        for (status, code) in [(400, "invalid_spec"), (403, "forbidden")] {
            assert!(matches!(a(status, code).error(), BackendError::Permanent(_)), "{status}");
        }
        // The plan's refusals name their limit: a 429 is tried again after its Retry-After, a 403
        // or 402 holds until the plan changes.
        let limited = |status: u16, code: &str, limit: Option<&str>| {
            let e = Answer { status: StatusCode::from_u16(status).unwrap(), body: json!({ "error": { "code": code, "message": "m", "limit": limit } }), retry_after: Some(12) }.error();
            match &e {
                BackendError::Limited(l, _) => (l.code.clone(), l.limit.clone(), l.retry_after, e.transient()),
                other => panic!("{status} {code}: {other:?}"),
            }
        };
        assert_eq!(limited(429, "limit_reached", Some("awake")), ("limit_reached".into(), Some("awake".into()), Some(12), true));
        assert_eq!(limited(429, "rate_limited", Some("creates_per_minute")), ("rate_limited".into(), Some("creates_per_minute".into()), Some(12), true));
        assert_eq!(limited(403, "size_not_allowed", Some("max_vm")), ("size_not_allowed".into(), Some("max_vm".into()), None, false));
        assert_eq!(limited(403, "account_suspended", None), ("account_suspended".into(), None, None, false));
        assert_eq!(limited(402, "spend_cap_reached", Some("spend_cap")), ("spend_cap_reached".into(), Some("spend_cap".into()), None, false));
        assert!(matches!(a(400, "invalid_spec").error(), BackendError::Permanent(m) if m == "machines: invalid_spec: m"));
        assert!(matches!(a(401, "unauthorized").error(), BackendError::Permanent(m) if m.contains("ROLL_MACHINES_API_KEY") && !m.contains("mk_")));
    }
}
