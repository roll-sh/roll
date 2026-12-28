//! GitHub Actions on roll's machines (docs/code/ci-actions.md): a job of a connected GitHub
//! organisation that says `runs-on: roll` runs on a virtual machine of its own, booted for it and
//! deleted after it.
//!
//! - **GitHub asks.** Each organisation has one runner scale set per size ([`SIZES`]). The node
//!   that holds the organisation's lease listens to them ([`sets`]) and has as many machines as
//!   GitHub has jobs, within the owner's plan and, while roll's machines are full, as it's the
//!   owner's turn ([`super::share`]). Everything else any node does.
//! - **A machine** ([`machines`]) boots GitHub's runner from roll's image, gets that runner's config
//!   from roll, and runs one job. Nothing is kept, so a fork's pull request gets what
//!   everyone gets and leaves nothing behind.
//! - **What stays warm** is the cache ([`cache`]): what GitHub's own cache action, Docker's builds
//!   and sccache use, kept by roll beside its machines, unchanged workflows and all.
//! - **What it costs** is roll CI's price for the time the job ran, counted by GitHub's word on when it
//!   started and ended. Booting is roll's.
//!
//! GitHub registers at most 1,500 runners for an organisation in five minutes, whoever runs them:
//! a project with more jobs than that runs them as roll's own checks ([`super::hosted`]).

pub mod api;
pub mod cache;
pub mod machines;
mod moving;
pub mod sets;
pub mod store;

use super::hosted::Backend;
use crate::Code;
use crate::agents::sandbox::SandboxBackend;
use crate::agents::sandbox::machines::{MachinesConfig, Purpose};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// What `runs-on` may say, and the vCPUs it gets ([`super::hosted::GB_PER_VCPU`] of memory each).
pub const SIZES: [(&str, u32); 5] = [("roll-1", 1), ("roll", 2), ("roll-4", 4), ("roll-8", 8), ("roll-16", 16)];

#[derive(Clone, Debug)]
pub struct ActionsConfig {
    pub backend: Backend,
    /// The roll API as machines reach it.
    pub api: String,
    /// Where the cache's bytes are, `None` for roll code's own store. Machines read and write them
    /// there directly: a store that charges for what leaves it charges for every restore.
    pub cache: Option<CacheStore>,
    /// Machines kept booted for whoever has a job next, by vCPUs: a job then starts in the time
    /// GitHub takes to register a runner.
    pub spares: Vec<(u32, u32)>,
    /// How often organisations turned on or off, and machines wanted, are looked at.
    pub tick: Duration,
    pub timing: gh_scaleset::Timing,
}

/// The cache's object store and roll's key to it.
#[derive(Clone)]
pub struct CacheStore(pub pg_storage::Objects);

impl std::fmt::Debug for CacheStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.description)
    }
}

impl ActionsConfig {
    pub fn new(backend: Backend, api: String) -> ActionsConfig {
        ActionsConfig { backend, api, cache: None, spares: Vec::new(), tick: Duration::from_secs(5), timing: gh_scaleset::Timing::default() }
    }

    /// `ROLL_CI_ACTIONS_IMAGE` (the image with GitHub's runner, pinned by digest) turns it on, with a
    /// key of its own at the machines service (`ROLL_CI_ACTIONS_API_KEY`) and `ROLL_CI_MACHINES_ROLL_URL`.
    /// `ROLL_CI_ACTIONS_SPARES` is `2:20,4:5` for twenty 2 vCPU machines and five 4 vCPU ones kept
    /// booted. `ROLL_CI_CACHE_BUCKET` with `_ENDPOINT`, `_REGION`, `_ACCESS_KEY_ID` and
    /// `_SECRET_ACCESS_KEY` is the cache's own store.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<ActionsConfig>> {
        let Some(image) = get("ROLL_CI_ACTIONS_IMAGE") else { return Ok(None) };
        let need = |name: &str| get(name).ok_or_else(|| anyhow::anyhow!("ROLL_CI_ACTIONS_IMAGE needs {name}"));
        let mut m = MachinesConfig::new(need("ROLL_CI_ACTIONS_API_KEY")?, image).map_err(|e| anyhow::anyhow!("ROLL_CI_ACTIONS_IMAGE: {e}"))?;
        m.purpose = Purpose::Actions;
        if let Some(u) = get("ROLL_MACHINES_URL") {
            m.url = u;
        }
        m.image_from = get("ROLL_CI_ACTIONS_IMAGE_FROM");
        let mut cfg = ActionsConfig::new(Backend::Machines(m), need("ROLL_CI_MACHINES_ROLL_URL")?);
        if let Some(bucket) = get("ROLL_CI_CACHE_BUCKET") {
            let need = |name: &str| get(name).ok_or_else(|| anyhow::anyhow!("ROLL_CI_CACHE_BUCKET needs {name}"));
            let store = pg_storage::StorageConfig::S3 { bucket, region: get("ROLL_CI_CACHE_REGION"), endpoint: get("ROLL_CI_CACHE_ENDPOINT"), prefix: None };
            cfg.cache = Some(CacheStore(pg_storage::Objects::with_key(&store, &need("ROLL_CI_CACHE_ACCESS_KEY_ID")?, &need("ROLL_CI_CACHE_SECRET_ACCESS_KEY")?)?));
        }
        for s in get("ROLL_CI_ACTIONS_SPARES").iter().flat_map(|s| s.split(',')) {
            let (vcpus, n) = s.trim().split_once(':').and_then(|(v, n)| Some((v.parse().ok()?, n.parse().ok()?))).ok_or_else(|| anyhow::anyhow!("ROLL_CI_ACTIONS_SPARES: {s:?} isn't <vCPUs>:<machines>"))?;
            anyhow::ensure!(SIZES.iter().any(|(_, size)| *size == vcpus), "ROLL_CI_ACTIONS_SPARES: no size has {vcpus} vCPUs");
            cfg.spares.push((vcpus, n));
        }
        Ok(Some(cfg))
    }
}

/// This node's part in it.
pub struct Actions {
    pub(crate) backend: Arc<dyn SandboxBackend>,
    transport: gh_scaleset::Transport,
    /// The organisations listened to here.
    listening: Mutex<HashMap<u64, Arc<sets::Listening>>>,
    /// What waits for a machine to be made at once: the machines service takes so many calls.
    making: tokio::sync::Semaphore,
    cache: OnceLock<ci_cache::CacheService>,
    /// Default branches read lately, by repository.
    branches: Mutex<HashMap<String, (std::time::Instant, String)>>,
}

impl Actions {
    pub fn new(cfg: Option<&ActionsConfig>) -> anyhow::Result<Option<Actions>> {
        let Some(cfg) = cfg else { return Ok(None) };
        let backend: Arc<dyn SandboxBackend> = match &cfg.backend {
            Backend::Machines(m) => Arc::new(crate::agents::sandbox::machines::Machines::new(m.clone())?),
            Backend::External(b) => b.clone(),
        };
        Ok(Some(Actions {
            backend,
            transport: gh_scaleset::Transport::new(cfg.timing)?,
            listening: Mutex::default(),
            making: tokio::sync::Semaphore::new(32),
            cache: OnceLock::new(),
            branches: Mutex::default(),
        }))
    }
}

impl Code {
    /// Both halves of what most of this needs: `None` where GitHub Actions don't run on roll.
    pub(crate) fn actions(&self) -> Option<(&Actions, &ActionsConfig)> {
        Some((self.ci_actions.as_ref()?, self.config.ci_actions.as_ref()?))
    }

    /// Why GitHub Actions can't run on roll here, if they can't.
    pub(crate) fn actions_missing(&self) -> Option<&'static str> {
        match () {
            _ if self.ci_actions.is_none() => Some("this server has no machines for GitHub Actions"),
            _ if self.github_hub().is_none() => Some("roll's GitHub App isn't configured on this server"),
            _ if self.ai.sealer.is_none() => Some("this server has no ROLL_SECRET_KEY"),
            _ => None,
        }
    }
}
