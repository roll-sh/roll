//! Roll-hosted sandboxes (docs/code/agents.md, "Sandboxes"): machines roll runs for an owner, each
//! a container running `roll agent up` with a machine token of its own, so it shows up on the canvas
//! like any other machine (`Machine.sandbox`).
//!
//! - A [`SandboxBackend`] creates, starts, stops, sleeps and deletes them: [`machines`] (roll's
//!   own fleet, the hosted product), [`docker`] (self-hosted and development) or Fargate (a
//!   self-hosted AWS deployment's isolated work; made by rolld).
//! - Requests record what the owner wants (`desired`); the owner's reconciler ([`reconcile`])
//!   makes the backend match, syncs what it reports into the sandbox and its machine (a `machine`
//!   event), and meters running time for billing. It runs on the node holding the lease
//!   `agents:<owner id>`, like everything else of the owner's agents (docs/code/cluster.md).
//! - A sandbox costs what its provider charges roll for it plus roll's markup
//!   ([`crate::pricing`]; docs/code/agents.md, "Metering"): each backend says what an hour of a
//!   size costs ([`SandboxBackend::hourly_cost`]), from the provider's rates ([`ResourceRates`]),
//!   and the reconciler charges each look's time at the rate then. On roll's machines the price
//!   is roll billing's list price and the bill is roll billing's: the sandbox's machine is in its
//!   namespace's account, held to that account's plan ([`billing`]).
//! - Sandboxes run only while their agents work ([`wake`]): the reconciler puts one to sleep
//!   ([`SandboxBackend::sleep`]: a stop, or a memory checkpoint on roll's machines) when its
//!   machine has been idle for `idle_stop`, and a command to it wakes it.
//! - What a sandbox needs to start (its machine token and the provider env the owner gave) is
//!   sealed with `ROLL_SECRET_KEY` until the backend has it, then dropped. It goes to the backend
//!   and nowhere else: never into a response, a log or an error.
//! - Values copied from roll secrets aren't sealed with the rest: only where they came from
//!   (`secrets_from`) and who copied them (`secrets_by`) are kept. At each create and start they
//!   are read again as that person or token may now, so a rotated value reaches the sandbox, and
//!   the backend starts it with them ([`SandboxBackend::start_with`]); once they may not, without
//!   them (`secrets_dropped`). A copied variable that doesn't resolve for its copier (a reference
//!   to a protected environment) is left unset and named (`secrets_unset`); a key of the folder it
//!   didn't copy never matters. A backend that can't change an instance's env starts it as it was
//!   made, or not at all once its copier may not. A sandbox from before `secrets_from` was kept
//!   only has its copier's right asked again, and keeps what it was made with.

pub mod api;
pub mod billing;
pub mod docker;
pub mod machines;
pub mod ports;
mod reconcile;
mod runs;
pub(crate) mod unpushed;
pub mod store;
mod wake;

use crate::pricing::{self, Markup, Rate};
use agent_proto::{HourlyPrice, SandboxPrice};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::sync::Notify;

pub use agent_proto::{SandboxDisk as Disk, SandboxTier as Tier};
pub use billing::{Namespaces, PlanLimit, ROLL_ACCOUNT};

/// A size owners pick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Size {
    pub name: String,
    pub cpu: u32,
    pub memory_gb: u32,
    pub disk_gb: u32,
    /// What it runs as: `shared` everywhere, `vm` (its own kernel) on roll's machines only.
    pub tier: Tier,
    /// What a running hour of it costs the operator (nano-dollars), when they said
    /// (`ROLL_SANDBOX_SIZES`): it wins over the backend's rates. Never on roll's machines, whose
    /// prices are roll billing's.
    #[serde(skip)]
    pub cost: Option<i64>,
}

impl Size {
    pub fn new(name: &str, cpu: u32, memory_gb: u32, disk_gb: u32) -> Size {
        Size { name: name.into(), cpu, memory_gb, disk_gb, tier: Tier::Shared, cost: None }
    }

    pub fn vm(name: &str, cpu: u32, memory_gb: u32, disk_gb: u32) -> Size {
        Size { tier: Tier::Vm, ..Size::new(name, cpu, memory_gb, disk_gb) }
    }

    /// The largest disk it may have, whatever its plan.
    pub fn max_disk_gb(&self) -> u32 {
        roll_billing::machines::max_disk_gb(u64::from(self.memory_gb) * 1024)
    }

    fn same_shape(&self, other: &Size) -> bool {
        (self.cpu, self.memory_gb, self.disk_gb, self.tier) == (other.cpu, other.memory_gb, other.disk_gb, other.tier)
    }
}

/// What a provider charges per hour for each resource of a sandbox, in nano-dollars
/// (`ROLL_SANDBOX_RATES`; the backends' built-in ones are theirs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceRates {
    pub vcpu: i64,
    pub memory_gb: i64,
    /// A GB of disk while it runs.
    pub disk_gb: i64,
    /// A GB of disk while it's stopped or asleep (zero where the provider keeps nothing).
    pub disk_gb_stopped: i64,
}

impl ResourceRates {
    /// `vcpu=0.0011,memory_gb=0.00096,disk_gb=0.00012,disk_gb_stopped=0.00012`: US dollars an
    /// hour; `vcpu` and `memory_gb` are needed, a disk rate left out is zero.
    pub fn parse(s: &str) -> anyhow::Result<ResourceRates> {
        const FORM: &str = "expected vcpu=USD,memory_gb=USD[,disk_gb=USD][,disk_gb_stopped=USD], dollars an hour";
        let mut r = ResourceRates::default();
        let (mut vcpu, mut memory) = (false, false);
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').ok_or_else(|| anyhow::anyhow!("{part:?}: {FORM}"))?;
            let n = pricing::parse_decimal(v, pricing::NANOS_PER_USD).ok_or_else(|| anyhow::anyhow!("{k}: {v:?} isn't an amount of dollars"))?;
            match k.trim() {
                "vcpu" => (r.vcpu, vcpu) = (n, true),
                "memory_gb" => (r.memory_gb, memory) = (n, true),
                "disk_gb" => r.disk_gb = n,
                "disk_gb_stopped" => r.disk_gb_stopped = n,
                other => anyhow::bail!("{other} isn't a rate: {FORM}"),
            }
        }
        if !(vcpu && memory) {
            anyhow::bail!("{FORM}");
        }
        Ok(r)
    }

    /// An hour of `size` as it asks: each resource at its rate.
    pub fn of(&self, size: &Size) -> HourlyCost {
        let disk = size.disk_gb as i64;
        HourlyCost { running: self.vcpu * size.cpu as i64 + self.memory_gb * size.memory_gb as i64 + self.disk_gb * disk, stopped: self.disk_gb_stopped * disk }
    }
}

/// What the provider charges roll for an hour of a sandbox, in nano-dollars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HourlyCost {
    pub running: i64,
    /// Stopped or asleep.
    pub stopped: i64,
}

/// What a sandbox is charged an hour: the provider's cost and roll's markup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxRates {
    pub cost: HourlyCost,
    pub markup: Markup,
}

impl SandboxRates {
    pub fn running(&self) -> Rate {
        Rate { cost: self.cost.running, markup: self.markup }
    }

    pub fn stopped(&self) -> Rate {
        Rate { cost: self.cost.stopped, markup: self.markup }
    }

    /// As the API and the canvas show it: the price alone, never its cost or the markup.
    pub fn info(&self) -> SandboxPrice {
        let hour = |r: Rate| HourlyPrice { price_usd: pricing::usd(r.price()) };
        SandboxPrice { running: hour(self.running()), stopped: hour(self.stopped()) }
    }
}

/// What a sandbox should be: what the owner asked for, or asleep (the reconciler stopped it while
/// idle; a command to it wakes it, as one to an owner-stopped sandbox does).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Desired {
    Running,
    Stopped,
    Asleep,
    Deleted,
}

impl Desired {
    pub fn as_str(self) -> &'static str {
        match self {
            Desired::Running => "running",
            Desired::Stopped => "stopped",
            Desired::Asleep => "asleep",
            Desired::Deleted => "deleted",
        }
    }

    fn parse(s: &str) -> Desired {
        match s {
            "stopped" => Desired::Stopped,
            "asleep" => Desired::Asleep,
            "deleted" => Desired::Deleted,
            _ => Desired::Running,
        }
    }

    /// Stopped at the backend, for whatever reason.
    pub fn is_stopped(self) -> bool {
        matches!(self, Desired::Stopped | Desired::Asleep)
    }
}

/// Sandboxes on this server (`Config::sandboxes`).
#[derive(Clone, Debug)]
pub struct SandboxConfig {
    /// Where sandboxes run; `None` turns them off (creating one is a 503).
    pub backend: Option<BackendConfig>,
    /// rolld joins the cluster before it plugs in the workspace. A lease acquired
    /// that early must wait for the real billing account.
    pub wait_for_namespaces: bool,
    /// What owners may pick from; the first is the default. `None`: the backend's
    /// ([`default_sizes`], or [`machines_sizes`] on roll's machines).
    pub sizes: Option<Vec<Size>>,
    /// The provider's rates, in place of the backend's built-in ones (`ROLL_SANDBOX_RATES`; needed
    /// on Fargate in a region roll has none for). Never on roll's machines.
    pub rates: Option<ResourceRates>,
    /// roll's markup on what the provider charges (`ROLL_SANDBOX_MARKUP_PERCENT`). `None`: 20%.
    /// Never on roll's machines: they're charged at roll billing's list prices, nothing on top.
    pub markup: Option<Markup>,
    /// Sandboxes one owner may have.
    pub max_per_owner: u32,
    /// How often an owner's reconciler looks at the backend (and meters).
    pub reconcile_every: Duration,
    /// A sandbox the backend hasn't created by then has failed.
    pub create_timeout: Duration,
    /// How often what the backend holds for roll is checked for strays ([`Code::sweep_sandboxes`]).
    pub sweep_every: Duration,
    /// The API URL sandboxes connect to (`ROLL_API_URL` inside them); default `Config::api_url`.
    pub api_url: Option<String>,
    /// A running sandbox whose machine did nothing for this long goes to sleep (is stopped until
    /// a command wakes it); zero keeps sandboxes up.
    pub idle_stop: Duration,
    /// A minute of a lifetime in idle minutes (tests shorten it).
    pub minute: Duration,
    /// A thread that shows nothing for this long (no record, no output, next to no CPU) no longer
    /// keeps its sandbox up; zero: it always does.
    pub stuck_stop: Duration,
    /// How long a command to a sleeping (or stopped) sandbox waits for it to wake and connect.
    pub wake_timeout: Duration,
}

#[derive(Clone, Debug)]
pub enum BackendConfig {
    /// roll's own machine fleet (machines.roll.sh): the hosted product.
    Machines(machines::MachinesConfig),
    Docker(docker::DockerConfig),
    /// `ROLL_SANDBOX_BACKEND=fargate`: each sandbox its own Fargate task. The embedding (rolld)
    /// makes the backend (code-preview's `sandbox::FargateSandboxes`) and puts it in as
    /// [`BackendConfig::External`].
    Fargate,
    /// A backend made outside this crate.
    External(ExternalBackend),
}

/// A backend made outside this crate (`Debug` shows its name).
#[derive(Clone)]
pub struct ExternalBackend(pub Arc<dyn SandboxBackend>);

impl std::fmt::Debug for ExternalBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ExternalBackend({})", self.0.name())
    }
}

impl Default for SandboxConfig {
    fn default() -> Self {
        SandboxConfig {
            backend: None,
            wait_for_namespaces: false,
            sizes: None,
            rates: None,
            markup: None,
            max_per_owner: 5,
            reconcile_every: Duration::from_secs(30),
            create_timeout: Duration::from_secs(15 * 60),
            sweep_every: Duration::from_secs(10 * 60),
            api_url: None,
            idle_stop: Duration::from_secs(30 * 60),
            minute: Duration::from_secs(60),
            stuck_stop: Duration::from_secs(2 * 3600),
            wake_timeout: Duration::from_secs(180),
        }
    }
}

/// `300`, `300s`, `5m` or `1h`.
fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (n, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => s.split_at(i),
        None => (s, "s"),
    };
    let n: u64 = n.parse().ok()?;
    let secs = match unit.trim() {
        "s" => n,
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3600)?,
        _ => return None,
    };
    Some(Duration::from_secs(secs))
}

/// The 2 vCPU / 4 GB, and two larger shapes.
pub fn default_sizes() -> Vec<Size> {
    vec![Size::new("standard", 2, 4, 8), Size::new("large", 4, 8, 16), Size::new("xlarge", 4, 16, 32)]
}

/// On roll's machines: the 2 vCPU / 4 GB and the larger shapes as `shared` machines, and the same
/// first two as `vm` machines (their own kernel: Docker runs in them natively).
pub fn machines_sizes() -> Vec<Size> {
    let mut sizes = default_sizes();
    sizes.extend([Size::vm("vm", 2, 4, 8), Size::vm("vm-large", 4, 8, 16)]);
    sizes
}

/// `name=cpu:memory_gb:disk_gb[:cost][@tier],…`: `cost` is what a running hour of it costs the
/// operator, in US cents (decimals allowed: `0.5`); `tier` is `shared` (the default) or `vm`
/// (roll's machines only).
pub fn parse_sizes(s: &str) -> anyhow::Result<Vec<Size>> {
    const FORM: &str = "expected name=cpu:memory_gb:disk_gb[:cost][@shared|@vm], cost in cents an hour";
    let mut out: Vec<Size> = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, rest) = part.split_once('=').ok_or_else(|| anyhow::anyhow!("size {part:?}: {FORM}"))?;
        let (rest, tier) = match rest.split_once('@') {
            None => (rest, Tier::Shared),
            Some((rest, "shared")) => (rest, Tier::Shared),
            Some((rest, "vm")) => (rest, Tier::Vm),
            Some(_) => anyhow::bail!("size {part:?}: {FORM}"),
        };
        let fields: Vec<&str> = rest.split(':').map(str::trim).collect();
        if !(3..=4).contains(&fields.len()) {
            anyhow::bail!("size {part:?}: {FORM}");
        }
        let n: Vec<u32> = fields[..3].iter().map(|x| x.parse::<u32>()).collect::<Result<_, _>>().map_err(|_| anyhow::anyhow!("size {part:?}: numbers expected"))?;
        let cost = match fields.get(3) {
            None => None,
            Some(c) => Some(pricing::parse_decimal(c, pricing::NANOS_PER_USD / 100).ok_or_else(|| anyhow::anyhow!("size {part:?}: {c:?} isn't an amount of cents"))?),
        };
        let name = name.trim();
        if n[0] == 0 || n[1] == 0 || name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            anyhow::bail!("size {part:?}: {FORM}");
        }
        if out.iter().any(|s| s.name == name) {
            anyhow::bail!("size {name} is named twice");
        }
        out.push(Size { cost, tier, ..Size::new(name, n[0], n[1], n[2]) });
    }
    if out.is_empty() {
        anyhow::bail!("no sizes");
    }
    Ok(out)
}

impl SandboxConfig {
    /// From the environment:
    /// - `ROLL_SANDBOX_BACKEND`: `machines` (the default when `ROLL_MACHINES_API_KEY` is set),
    ///   `docker` or `fargate` (rolld,
    ///   with `ROLL_CODE_RUNNER=fargate`; docs/cloud/README.md, "Isolated work")
    /// - machines: `ROLL_MACHINES_API_KEY`, `ROLL_MACHINES_IMAGE` (digest-pinned), `ROLL_MACHINES_URL`
    ///   (no region: machines places them; no prices: roll billing's), `ROLL_MACHINES_IMAGE_FROM`
    ///   (where the deploy publishes a newer image, [`machines::PIN_KEY`]; default `ROLL_SWAP_SOURCE`,
    ///   the fleet's releases)
    /// - docker: `ROLL_SANDBOX_IMAGE`, `ROLL_SANDBOX_RUNTIME` (`auto`: `runsc` when Docker has it),
    ///   `ROLL_SANDBOX_DOCKER_NETWORK` (default: `roll-sandboxes`, made on first use),
    ///   `ROLL_SANDBOX_DOCKER_HOST_GATEWAY` (`1`: `host.docker.internal`), `ROLL_SANDBOX_DOCKER_DISK_LIMIT`
    ///   (`1`: `--storage-opt size=`)
    /// - `ROLL_SANDBOX_SIZES` (`name=cpu:memory_gb:disk_gb[:cost][@tier],…`, cost in cents a running
    ///   hour, tier `shared` or `vm`), `ROLL_SANDBOX_MAX_PER_OWNER`, `ROLL_SANDBOX_API_URL`
    /// - `ROLL_SANDBOX_RATES` (the provider's, [`ResourceRates::parse`]), `ROLL_SANDBOX_MARKUP_PERCENT`
    ///   (`20`); neither (nor a size's cost) on machines, whose prices are roll billing's
    /// - `ROLL_SANDBOX_IDLE_STOP` (`30m`; `0` keeps sandboxes up), `ROLL_SANDBOX_WAKE_TIMEOUT` (`180s`):
    ///   seconds, or with `s`, `m` or `h`
    pub fn from_env() -> anyhow::Result<SandboxConfig> {
        Self::from_lookup(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<SandboxConfig> {
        let mut c = SandboxConfig::default();
        let machines_key = get("ROLL_MACHINES_API_KEY");
        let backend = get("ROLL_SANDBOX_BACKEND").or_else(|| machines_key.as_ref().map(|_| "machines".into()));
        c.backend = match backend.as_deref() {
            None | Some("none") => None,
            Some("machines") => {
                let api_key = machines_key.ok_or_else(|| anyhow::anyhow!("ROLL_SANDBOX_BACKEND=machines needs ROLL_MACHINES_API_KEY"))?;
                let image = get("ROLL_MACHINES_IMAGE").ok_or_else(|| anyhow::anyhow!("the machines backend needs ROLL_MACHINES_IMAGE, the agent sandbox image pinned by digest (registry/repo@sha256:…)"))?;
                let mut m = machines::MachinesConfig::new(api_key, image).map_err(|e| anyhow::anyhow!("ROLL_MACHINES_IMAGE: {e}"))?;
                if let Some(u) = get("ROLL_MACHINES_URL") {
                    m.url = u;
                }
                m.image_from = get("ROLL_MACHINES_IMAGE_FROM").or_else(|| get("ROLL_SWAP_SOURCE"));
                Some(BackendConfig::Machines(m))
            }
            Some("docker") => {
                let mut d = docker::DockerConfig::default();
                if let Some(i) = get("ROLL_SANDBOX_IMAGE") {
                    d.image = i;
                }
                if let Some(r) = get("ROLL_SANDBOX_RUNTIME") {
                    d.runtime = docker::Runtime::parse(&r);
                }
                d.network = get("ROLL_SANDBOX_DOCKER_NETWORK");
                if let Some(n) = d.network.as_deref().filter(|n| !docker::network_allowed(n)) {
                    anyhow::bail!("ROLL_SANDBOX_DOCKER_NETWORK: sandboxes never join the {n} network");
                }
                d.host_gateway = get("ROLL_SANDBOX_DOCKER_HOST_GATEWAY").is_some_and(|v| v == "1" || v == "true");
                d.disk_limit = get("ROLL_SANDBOX_DOCKER_DISK_LIMIT").is_some_and(|v| v == "1" || v == "true");
                Some(BackendConfig::Docker(d))
            }
            Some("fargate") => Some(BackendConfig::Fargate),
            // Gone (roll's machines host sandboxes now): a node still configured for it starts
            // with sandboxes off rather than not at all, until its settings say machines.
            Some("agent37") => {
                tracing::warn!("ROLL_SANDBOX_BACKEND=agent37 is no longer a backend: sandboxes are off; set it to machines (ROLL_MACHINES_API_KEY, ROLL_MACHINES_IMAGE)");
                None
            }
            Some(other) => anyhow::bail!("ROLL_SANDBOX_BACKEND is machines, docker, fargate or none, not {other}"),
        };
        if let Some(s) = get("ROLL_SANDBOX_SIZES") {
            c.sizes = Some(parse_sizes(&s).map_err(|e| anyhow::anyhow!("ROLL_SANDBOX_SIZES: {e}"))?);
        }
        if let Some(r) = get("ROLL_SANDBOX_RATES") {
            c.rates = Some(ResourceRates::parse(&r).map_err(|e| anyhow::anyhow!("ROLL_SANDBOX_RATES: {e}"))?);
        }
        if let Some(m) = get("ROLL_SANDBOX_MARKUP_PERCENT") {
            c.markup = Some(Markup::parse(&m).ok_or_else(|| anyhow::anyhow!("ROLL_SANDBOX_MARKUP_PERCENT is a whole number of percent up to 1000, not {m:?}"))?);
        }
        c.check_sizes(backend.as_deref()).map_err(|e| anyhow::anyhow!("ROLL_SANDBOX_SIZES: {e}"))?;
        c.check_no_money()?;
        if let Some(n) = get("ROLL_SANDBOX_MAX_PER_OWNER") {
            c.max_per_owner = n.parse().map_err(|_| anyhow::anyhow!("ROLL_SANDBOX_MAX_PER_OWNER is a number"))?;
        }
        c.api_url = get("ROLL_SANDBOX_API_URL");
        if let Some(d) = get("ROLL_SANDBOX_IDLE_STOP") {
            c.idle_stop = parse_duration(&d).ok_or_else(|| anyhow::anyhow!("ROLL_SANDBOX_IDLE_STOP is a duration (300, 300s, 5m), not {d:?}"))?;
        }
        if let Some(d) = get("ROLL_SANDBOX_STUCK_STOP") {
            c.stuck_stop = parse_duration(&d).ok_or_else(|| anyhow::anyhow!("ROLL_SANDBOX_STUCK_STOP is a duration (7200, 120m, 2h), not {d:?}"))?;
        }
        if let Some(d) = get("ROLL_SANDBOX_WAKE_TIMEOUT") {
            c.wake_timeout = parse_duration(&d)
                .filter(|d| !d.is_zero())
                .ok_or_else(|| anyhow::anyhow!("ROLL_SANDBOX_WAKE_TIMEOUT is a duration over zero (180, 3m), not {d:?}"))?;
        }
        Ok(c)
    }

    fn on_machines(&self) -> bool {
        matches!(self.backend, Some(BackendConfig::Machines(_)))
    }

    /// The sizes on offer: the operator's, else the backend's.
    pub fn sizes(&self) -> Vec<Size> {
        match &self.sizes {
            Some(s) => s.clone(),
            None if self.on_machines() => machines_sizes(),
            None => default_sizes(),
        }
    }

    /// roll's markup: 0% on roll's machines (roll billing's list prices are what's charged), else
    /// the operator's, or 20% on a provider's.
    pub fn markup(&self) -> Markup {
        if self.on_machines() {
            return Markup(0);
        }
        self.markup.unwrap_or_default()
    }

    /// Roll's machines hold no money: their prices are roll billing's (docs/billing.md), so a
    /// rate, a markup or a size's cost set for them is a config error rather than ignored.
    fn check_no_money(&self) -> anyhow::Result<()> {
        if !self.on_machines() {
            return Ok(());
        }
        let what = if self.rates.is_some() {
            Some("ROLL_SANDBOX_RATES")
        } else if self.markup.is_some() {
            Some("ROLL_SANDBOX_MARKUP_PERCENT")
        } else {
            self.sizes.iter().flatten().any(|s| s.cost.is_some()).then_some("a size's cost in ROLL_SANDBOX_SIZES")
        };
        match what {
            Some(w) => anyhow::bail!("{w} doesn't apply to roll's machines: their prices are roll billing's list prices (docs/billing.md)"),
            None => Ok(()),
        }
    }

    /// Only roll's machines run `vm` sizes.
    /// A `vm` size runs only on roll's machines, and there a size's disk is at most what machines
    /// allows its memory (64 GB, or 16 GB per GB past 4 GB; at most 256 GB).
    fn check_sizes(&self, backend: Option<&str>) -> anyhow::Result<()> {
        let sizes = self.sizes();
        if backend.is_some_and(|b| b != "machines")
            && let Some(vm) = sizes.iter().find(|s| s.tier == Tier::Vm)
        {
            anyhow::bail!("size {} is a vm, which only the machines backend runs (not {})", vm.name, backend.unwrap_or_default());
        }
        if backend == Some("machines") {
            for s in &sizes {
                let max = s.max_disk_gb();
                if s.disk_gb > max {
                    anyhow::bail!("size {} has a {} GB disk; on roll's machines {} GB of memory takes up to {max} GB", s.name, s.disk_gb, s.memory_gb);
                }
            }
        }
        Ok(())
    }
}

/// What a backend needs to create a sandbox. `env` holds secrets (the machine token, the owner's
/// provider keys): `Debug` shows only its names.
#[derive(Clone)]
pub struct SandboxSpec {
    /// roll's id (`sbx_…`): backends name and label what they make with it, so a create whose
    /// answer was lost is found again.
    pub id: String,
    pub name: String,
    pub size: Size,
    pub env: BTreeMap<String, String>,
    /// The billing account its machine goes in (`org_…`, `usr_…`, or [`ROLL_ACCOUNT`]): set for a
    /// backend that [bills accounts](SandboxBackend::bills_accounts), empty for the others.
    pub account: String,
    /// The backend's id of the sandbox it starts as a copy of.
    pub copy_of: Option<String>,
    /// Of a copy, which starts with the env of the sandbox it's of under its own: those it doesn't.
    pub unset: Vec<String>,
}

impl std::fmt::Debug for SandboxSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxSpec").field("id", &self.id).field("name", &self.name).field("size", &self.size).field("env", &self.env.keys().collect::<Vec<_>>()).field("account", &self.account).field("copy_of", &self.copy_of).finish()
    }
}

/// `env` without a name that makes programs load code ([`agent_proto::SANDBOX_ENV_INJECTION`]):
/// what every backend hands a sandbox, kept envs too.
pub fn without_injection(env: &mut BTreeMap<String, String>) {
    env.retain(|k, _| !agent_proto::sandbox_env_injects(k));
}

/// How a start changes a sandbox's env ([`SandboxBackend::start_with`]): the values copied from
/// roll secrets as their copier reads them now, and the variables to take out. `Debug` shows only
/// names.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvChange {
    pub set: BTreeMap<String, String>,
    pub unset: Vec<String>,
}

impl EnvChange {
    /// Also takes out every name that makes programs load code a backend may still hold from
    /// before roll refused them ([`agent_proto::SANDBOX_ENV_INJECTION_KNOWN`]; a backend that
    /// sees the env, docker, takes out every such name in [`EnvChange::apply`]).
    pub fn scrub(&mut self) {
        self.set.retain(|k, _| !agent_proto::sandbox_env_injects(k));
        for k in agent_proto::SANDBOX_ENV_INJECTION_KNOWN {
            if !self.unset.iter().any(|u| u == k) {
                self.unset.push((*k).to_string());
            }
        }
    }

    /// `env` with the change made.
    pub fn apply(&self, env: &mut BTreeMap<String, String>) {
        // Nor one that makes programs load code, kept from before roll refused them.
        env.retain(|k, _| !self.unset.contains(k) && !agent_proto::sandbox_env_injects(k));
        env.extend(self.set.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}

impl std::fmt::Debug for EnvChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvChange").field("set", &self.set.keys().collect::<Vec<_>>()).field("unset", &self.unset).finish()
    }
}

/// What a backend says a sandbox is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendState {
    Creating,
    Running,
    Stopped,
    /// Stopped with a memory snapshot. A normal wake must preserve it.
    Sleeping,
    /// On its way between states (starting, stopping, restarting): look again later.
    Busy,
    /// Asked to run, and no server took it: none has room (`full`), or the ones that tried
    /// failed. It's asked again at every look, so it comes up as soon as one does.
    Waiting { full: bool, why: String },
    Failed(String),
    /// The backend has no such sandbox.
    Gone,
}

/// What an owner reads when the backend fails them: roll's words, never the backend's (its name,
/// its codes, anything about roll's account there). The backend's own words go to the server's
/// log (`reconcile`'s `note`).
pub(crate) const TRANSIENT: &str = "Its host isn't answering right now. roll keeps trying.";
/// No server has room for it now: it waits its turn, and roll asks again at every look.
pub(crate) const NO_ROOM: &str = "Every server is full right now. It starts by itself as soon as there's room.";
/// The backend refused what was asked (a create, a start, a stop): it stays as it was.
pub(crate) const REFUSED: &str = "Its host refused that. Try again later, or delete it and make another.";
/// The backend says the sandbox failed, or no longer has it.
pub(crate) const FAILED: &str = "It stopped working on its host. Delete it and make another.";

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// Worth trying again (network, capacity, a state in transition).
    #[error("{0}")]
    Transient(String),
    /// No server has room for it now: tried again at every look.
    #[error("{0}")]
    NoRoom(String),
    /// Won't work as asked (refused, misconfigured).
    #[error("{0}")]
    Permanent(String),
    /// The account's plan refused it (roll's machines' quotas, or roll billing's spend cap): the
    /// limit, and what the person reads. Tried again while it's a 429
    /// ([`PlanLimit::transient`]); otherwise it holds until the plan changes.
    #[error("{1}")]
    Limited(PlanLimit, String),
    /// roll's own reason, not the backend's (its copied secrets can't be read or taken out):
    /// shown to the owner as it is.
    #[error("{0}")]
    Ours(String),
}

impl BackendError {
    /// Nothing is wrong: there's no room for it now, on any server or in the key's own limits.
    pub fn no_room(&self) -> bool {
        match self {
            BackendError::NoRoom(_) => true,
            BackendError::Limited(l, _) => l.transient(),
            _ => false,
        }
    }

    /// Worth trying again at the next look.
    pub fn transient(&self) -> bool {
        match self {
            BackendError::Transient(_) | BackendError::NoRoom(_) => true,
            BackendError::Permanent(_) | BackendError::Ours(_) => false,
            BackendError::Limited(l, _) => l.transient(),
        }
    }
}

/// One page of a backend's reseal of what it keeps sealed with the deployment key outside the
/// control database ([`SandboxBackend::reseal_kept`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptPage {
    /// The last entry the page looked at, where the next one starts after; `None`: none was
    /// left, the pass is done.
    pub last: Option<String>,
    /// Sealed again with the current key.
    pub resealed: u64,
    /// Opened by no key here (a key dropped too soon): left as it is.
    pub unopened: u64,
}

/// A sandbox a backend holds that roll made: its id there, and roll's id it's tagged with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tagged {
    pub backend_id: String,
    pub sandbox_id: String,
}

/// The backend reports the requested image while a host still has to boot it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendImage {
    pub name: String,
    pub pending: bool,
}

/// What one look at a sandbox's backend finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub state: BackendState,
    pub image: Option<BackendImage>,
    /// Its disk now, where that can change.
    pub disk: Option<Disk>,
}

impl From<BackendState> for Seen {
    fn from(state: BackendState) -> Seen {
        Seen { state, image: None, disk: None }
    }
}

/// Where sandboxes run. Every call is idempotent: the reconciler repeats them.
#[async_trait]
pub trait SandboxBackend: Send + Sync {
    /// `machines`, `docker` or `fargate`: kept on the sandbox's row and in logs, never
    /// in an answer.
    fn name(&self) -> &'static str;
    /// What the provider charges roll for an hour of a sandbox of `size`, running and stopped.
    fn hourly_cost(&self, size: &Size) -> HourlyCost;
    /// Create sandbox `spec.id` and start it: the backend's id for it. If it exists already (a
    /// create whose answer was lost), its id.
    async fn create(&self, spec: &SandboxSpec) -> Result<String, BackendError>;
    /// The reconciler already looked for an orphan under the sandbox lock. Backends
    /// that do the same lookup in create can skip the second round trip.
    async fn create_missing(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        self.create(spec).await
    }
    /// The backend's id of roll's sandbox `sandbox_id`, if it has one.
    async fn find(&self, sandbox_id: &str) -> Result<Option<String>, BackendError> {
        Ok(self.tagged().await?.into_iter().find(|t| t.sandbox_id == sandbox_id).map(|t| t.backend_id))
    }
    /// Everything the backend holds that roll made (by its tag), leaving out what's being deleted.
    async fn tagged(&self) -> Result<Vec<Tagged>, BackendError>;
    async fn status(&self, backend_id: &str) -> Result<BackendState, BackendError>;
    /// The configured image, when a sandbox can move to it.
    fn image(&self) -> Option<String> {
        None
    }
    /// Whether what a sandbox made now boots is known to lay a fresh home out for two users
    /// (docs/code/agents.md, "Two users"): only then does its env say so (`ROLL_AGENT_LAYOUT`).
    /// Unknown is `false`.
    async fn two_users(&self) -> bool {
        false
    }
    /// Read where the image is published again (machines: the deploy's pin). `true`: [`Self::image`]
    /// changed.
    async fn refresh_image(&self) -> Result<bool, BackendError> {
        Ok(false)
    }
    /// Learn again what it can do now ([`Self::copies`]): its servers are updated on their own.
    async fn refresh_features(&self) -> Result<(), BackendError> {
        Ok(())
    }
    /// Read the actual image with the state, including for sandboxes made before it was recorded.
    async fn inspect(&self, backend_id: &str) -> Result<Seen, BackendError> {
        Ok(self.status(backend_id).await?.into())
    }
    /// Make its disk `gb` (never smaller than it is) and let it grow by itself up to `max_gb`; what
    /// isn't given stays. At once, under what runs on it.
    async fn resize_disk(&self, _backend_id: &str, _gb: Option<u32>, _max_gb: Option<u32>) -> Result<Disk, BackendError> {
        Err(BackendError::Ours("This sandbox's disk can't change its size.".into()))
    }
    /// Move to the configured image, keeping the home and restarting only a running sandbox.
    async fn update_image(&self, _backend_id: &str, _spec: &SandboxSpec, _running: bool) -> Result<BackendImage, BackendError> {
        Err(BackendError::Ours("This sandbox can't change images.".into()))
    }
    /// Ask the fleet to pull the image ahead of the first create.
    async fn warm_images(&self) -> Result<(), BackendError> {
        Ok(())
    }
    async fn start(&self, backend_id: &str) -> Result<(), BackendError>;
    /// Start it with its env changed by `change`, its data kept: what it was made with, with the
    /// copied values read again (`set`) and the ones roll took back or that are gone (`unset`).
    /// `spec` is its id, name and size (its env is ignored). `false`: this backend can't change
    /// what an instance was made with, so nothing was started.
    async fn start_with(&self, backend_id: &str, spec: &SandboxSpec, change: &EnvChange) -> Result<bool, BackendError> {
        let _ = (backend_id, spec, change);
        Ok(false)
    }
    async fn stop(&self, backend_id: &str) -> Result<(), BackendError>;
    /// Put it to sleep while it's idle; [`SandboxBackend::start`] wakes it. A stop, unless the
    /// backend has something cheaper to wake (roll's machines checkpoint its memory).
    async fn sleep(&self, backend_id: &str) -> Result<(), BackendError> {
        self.stop(backend_id).await
    }
    /// Delete it and its data. One that's already gone counts as deleted.
    async fn delete(&self, backend_id: &str) -> Result<(), BackendError>;
    /// Whether a new sandbox can start as a copy of another's disk ([`SandboxSpec::copy_of`]).
    fn copies(&self) -> bool {
        false
    }
    /// Whether what it makes is in a billing account (roll's machines): then the reconciler picks
    /// the account ([`SandboxSpec::account`]), asks roll billing before each create, and moves a
    /// machine whose account changed ([`SandboxBackend::move_account`]).
    fn bills_accounts(&self) -> bool {
        false
    }
    /// Put it in `account` from now on (its usage too), where it stays running.
    async fn move_account(&self, backend_id: &str, account: &str) -> Result<(), BackendError> {
        let _ = (backend_id, account);
        Ok(())
    }
    /// After a deployment-key rotation, one page of what the backend keeps sealed with the
    /// deployment key outside the control database, after `after` (the last entry a page did),
    /// sealed again with the current key; each entry replaced only while it's still the one read
    /// (a write meanwhile wins). `None`: it keeps nothing so. roll code's reseal calls it
    /// (`src/reseal.rs`), only on a node that seals with the rotation's new key.
    async fn reseal_kept(&self, after: Option<&str>) -> Result<Option<KeptPage>, BackendError> {
        let _ = after;
        Ok(None)
    }
}

/// Sandboxes' live state on this node: the backend and the owners' reconcilers.
pub struct Sandboxes {
    pub(crate) backend: Option<Arc<dyn SandboxBackend>>,
    /// The sizes on offer (what the operator said they cost) and roll's markup.
    sizes: Vec<Size>,
    markup: Markup,
    reconcilers: Mutex<HashMap<String, Arc<Reconciler>>>,
    /// One look at a sandbox at a time (the reconciler's, the sweep's, or a request's).
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The sweep runs on this node (it acts only while it holds the singleton).
    sweeping: AtomicBool,
    /// The link each machine had when the reconciler stopped its sandbox, by machine: a wake
    /// waits for a newer one (that link belongs to a daemon on its way down).
    stopped_links: Mutex<HashMap<String, Option<u64>>>,
    /// Whose namespace owners and projects are (rolld, through `Code::set_sandbox_billing`).
    namespaces: std::sync::OnceLock<Arc<dyn Namespaces>>,
    namespaces_ready: Notify,
    /// Roll billing, when it's on: spend caps and accounts' quotas.
    billing: std::sync::OnceLock<Arc<roll_billing::Billing>>,
    /// Sandboxes a 429 held back, by id: not tried again before then (ms; its `Retry-After`).
    held: Mutex<HashMap<String, i64>>,
}

struct Reconciler {
    wake: Notify,
    /// Kicked since the reconciler last looked: it looks again before it stops.
    kicked: AtomicBool,
    /// When it started on this node (ms). Nothing sleeps sooner than one idle window after: what
    /// a previous process (or node) saw since the last durable `last_active_at` is unknown.
    since: i64,
}

impl Sandboxes {
    pub fn new(config: &SandboxConfig) -> anyhow::Result<Sandboxes> {
        let backend: Option<Arc<dyn SandboxBackend>> = match &config.backend {
            None => None,
            Some(BackendConfig::Machines(c)) => {
                config.check_no_money()?;
                Some(Arc::new(machines::Machines::new(c.clone())?))
            }
            Some(BackendConfig::Docker(c)) => Some(Arc::new(docker::Docker::new(c.clone(), config.rates))),
            Some(BackendConfig::External(b)) => Some(b.0.clone()),
            Some(BackendConfig::Fargate) => {
                anyhow::bail!("ROLL_SANDBOX_BACKEND=fargate runs sandboxes as Fargate tasks: it needs ROLL_CODE_RUNNER=fargate and its settings")
            }
        };
        let sizes = config.sizes();
        if let Some(b) = &backend {
            config.check_sizes(Some(b.name()))?;
        }
        Ok(Sandboxes {
            backend,
            sizes,
            markup: config.markup(),
            reconcilers: Mutex::default(),
            locks: Mutex::default(),
            sweeping: AtomicBool::new(false),
            stopped_links: Mutex::default(),
            namespaces: std::sync::OnceLock::new(),
            namespaces_ready: Notify::new(),
            billing: std::sync::OnceLock::new(),
            held: Mutex::default(),
        })
    }

    /// `machines`, `docker` or `fargate`, for the operator's log; `None` when sandboxes
    /// are off. Never in an answer.
    pub fn backend_name(&self) -> Option<&'static str> {
        self.backend.as_ref().map(|b| b.name())
    }

    /// Sandboxes run in this server's own Docker, so they reach what it reaches (a gateway on
    /// the same network; `SandboxInfo.local`). Never which backend it is: that isn't the
    /// customer's to see.
    pub fn local(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.name() == "docker")
    }

    /// The sizes on offer; the first is the default.
    pub fn sizes(&self) -> &[Size] {
        &self.sizes
    }

    /// roll's markup on what the provider charges.
    pub fn markup(&self) -> Markup {
        self.markup
    }

    /// What a sandbox of `size` is charged an hour now: what the operator said a running hour of
    /// that size costs them, else what the backend's provider charges (nothing with sandboxes
    /// off), plus roll's markup.
    pub fn rates(&self, size: &Size) -> SandboxRates {
        let mut cost = self.backend.as_ref().map(|b| b.hourly_cost(size)).unwrap_or_default();
        if let Some(stated) = self.sizes.iter().find(|s| s.name == size.name && s.same_shape(size)).and_then(|s| s.cost) {
            cost.running = stated;
        }
        SandboxRates { cost, markup: self.markup }
    }

    fn lock(&self, sandbox_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock();
        if locks.len() > 1024 {
            locks.retain(|_, l| Arc::strong_count(l) > 1);
        }
        locks.entry(sandbox_id.to_string()).or_default().clone()
    }
}

/// `[from, to)` (ms) split at UTC month boundaries: `(YYYY-MM, ms)` for each month it touches.
pub fn split_by_month(from: i64, to: i64) -> Vec<(String, i64)> {
    use chrono::{Datelike, TimeZone, Utc};
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let Some(d) = Utc.timestamp_millis_opt(at).single() else { break };
        let (y, m) = if d.month() == 12 { (d.year() + 1, 1) } else { (d.year(), d.month() + 1) };
        let next = Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0).single().map_or(to, |n| n.timestamp_millis());
        let end = next.min(to);
        out.push((d.format("%Y-%m").to_string(), end - at));
        at = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_split_at_their_boundaries() {
        use chrono::{TimeZone, Utc};
        let t = |y, m, d, h| Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap().timestamp_millis();
        assert_eq!(split_by_month(t(2026, 1, 31, 23), t(2026, 2, 1, 2)), vec![("2026-01".into(), 3_600_000), ("2026-02".into(), 7_200_000)]);
        assert_eq!(split_by_month(t(2026, 12, 31, 0), t(2027, 1, 1, 1)), vec![("2026-12".into(), 86_400_000), ("2027-01".into(), 3_600_000)]);
        assert_eq!(split_by_month(t(2026, 5, 1, 0), t(2026, 5, 1, 0)), vec![]);
    }

    #[test]
    fn sizes_and_env_config() {
        // A size's cost is the operator's, in cents a running hour; without one the backend's.
        let s = parse_sizes("small=2:4:8:0.36, big=4:16:32").unwrap();
        assert_eq!((s[0].cost, s[1].cost), (Some(3_600_000), None));
        // A tier after the numbers; none is `shared`.
        let s = parse_sizes("small=2:4:8:0.36@shared, vm=2:4:8@vm, big=4:16:32").unwrap();
        assert_eq!((s[0].tier, s[0].cost, s[1].tier, s[1].cost, s[2].tier), (Tier::Shared, Some(3_600_000), Tier::Vm, None, Tier::Shared));
        for bad in ["", "x=1:2", "x=0:2:3:4", "=1:2:3:4", "a=1:1:1:1,a=1:1:1:1", "a b=1:1:1:1", "x=1:2:3:-1", "x=1:2:3:4:5", "x=1:2:3@gpu", "x=1:2:3@"] {
            assert!(parse_sizes(bad).is_err(), "{bad}");
        }
        let r = ResourceRates::parse("vcpu=0.03238, memory_gb=0.00356, disk_gb=0.000111").unwrap();
        assert_eq!((r.vcpu, r.memory_gb, r.disk_gb, r.disk_gb_stopped), (32_380_000, 3_560_000, 111_000, 0));
        // A size's hour from them: its vCPUs, memory and disk running; its disk alone stopped.
        let r = ResourceRates::parse("vcpu=0.001, memory_gb=0.0005, disk_gb=0.0001, disk_gb_stopped=0.0001").unwrap().of(&default_sizes()[0]);
        assert_eq!((r.running, r.stopped), (4_800_000, 800_000));
        for bad in ["vcpu=1", "vcpu=1,memory_gb=x", "vcpu=1,memory_gb=1,gpu=1"] {
            assert!(ResourceRates::parse(bad).is_err(), "{bad}");
        }
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert!(SandboxConfig::from_lookup(env(&[])).unwrap().backend.is_none());
        let c = SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_BACKEND", "docker"), ("ROLL_SANDBOX_MAX_PER_OWNER", "2")])).unwrap();
        assert!(matches!(c.backend, Some(BackendConfig::Docker(_))));
        assert_eq!((c.max_per_owner, c.markup(), c.rates), (2, Markup(20), None));
        assert_eq!(c.sizes(), default_sizes());
        let c = SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_MARKUP_PERCENT", "35"), ("ROLL_SANDBOX_RATES", "vcpu=0.001,memory_gb=0.001")])).unwrap();
        assert_eq!((c.markup(), c.rates.map(|r| r.vcpu)), (Markup(35), Some(1_000_000)));
        assert!(SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_MARKUP_PERCENT", "20%")])).is_err());
        let c = SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_BACKEND", "docker"), ("ROLL_SANDBOX_RUNTIME", "runsc")])).unwrap();
        assert!(matches!(c.backend, Some(BackendConfig::Docker(ref d)) if d.runtime == docker::Runtime::Named("runsc".into())));
        // agent37 is gone: a node still set to it starts, with sandboxes off.
        assert!(SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_BACKEND", "agent37")])).unwrap().backend.is_none());
        assert!(SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_BACKEND", "k8s")])).is_err());
        // Sleeping: thirty minutes idle by default, `0` keeps sandboxes up.
        let c = SandboxConfig::from_lookup(env(&[])).unwrap();
        assert_eq!((c.idle_stop, c.wake_timeout), (Duration::from_secs(1800), Duration::from_secs(180)));
        let c = SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_IDLE_STOP", "0"), ("ROLL_SANDBOX_WAKE_TIMEOUT", "4m")])).unwrap();
        assert_eq!((c.idle_stop, c.wake_timeout), (Duration::ZERO, Duration::from_secs(240)));
        assert_eq!(SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_IDLE_STOP", "90s")])).unwrap().idle_stop, Duration::from_secs(90));
        assert_eq!(SandboxConfig::from_lookup(env(&[("ROLL_SANDBOX_IDLE_STOP", "1h")])).unwrap().idle_stop, Duration::from_secs(3600));
        for bad in [("ROLL_SANDBOX_IDLE_STOP", "soon"), ("ROLL_SANDBOX_IDLE_STOP", "5d"), ("ROLL_SANDBOX_WAKE_TIMEOUT", "0")] {
            assert!(SandboxConfig::from_lookup(move |k: &str| (k == bad.0).then(|| bad.1.to_string())).is_err(), "{bad:?}");
        }
        // A spec's env values never show in Debug output either.
        let spec = SandboxSpec { id: "sbx_1".into(), name: "n".into(), size: default_sizes()[0].clone(), env: [("ROLL_AGENT_TOKEN".to_string(), "rlm_secret".to_string())].into(), account: String::new(), copy_of: None, unset: Vec::new() };
        let d = format!("{spec:?}");
        assert!(d.contains("ROLL_AGENT_TOKEN") && !d.contains("rlm_secret"), "{d}");
    }
}
