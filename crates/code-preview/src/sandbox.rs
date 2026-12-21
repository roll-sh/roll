//! Agent sandboxes on Fargate (`ROLL_SANDBOX_BACKEND=fargate`; docs/code/agents.md,
//! "Sandboxes"): each running sandbox is one task of the sandbox template (the sandbox image's
//! `roll agent up`, and `fetch` before it), in the isolated security group, with a task role
//! that can do nothing. Its backend id is its name, `roll-sbx-<id>`, which every task of it is
//! started as.
//!
//! A stopped sandbox has no task, so starting one again needs its env (the machine token, the
//! owner's provider keys) again: this backend keeps it sealed with `ROLL_SECRET_KEY` in S3
//! (`code/sandboxes/<id>.sealed`; bundles' `code/runs/` expires in a day) until the sandbox is deleted. Each start hands it to the
//! task the way checks get theirs: in a bundle behind a presigned URL, never in the `RunTask`
//! request. `fetch` writes it to `/roll/env`, which the image's static entrypoint
//! (deploy/agent/entry.c, `ROLL_AGENT_ENV_FILE`) reads and removes before anything dynamic runs,
//! so the tenant's env reaches only what agents run (the template's command starts that entrypoint
//! when the image has it, else sources the file as an older image always did). Names that make programs load code are never
//! kept or handed over (`without_injection`).
//!
//! After a deployment-key rotation roll code's reseal (`code_control::reseal`, the cluster
//! singleton `reseal`) has this backend seal each kept env that only an older key opens again
//! with the current one, a page of [`RESEAL_PAGE`] at a time by key ([`SandboxBackend::reseal_kept`]).
//! Each is replaced only while it's still the object read (S3's `If-Match` on its ETag): a start
//! that wrote it meanwhile, or a delete, wins. A bucket that can't do that (`conditional_put`
//! disabled) has none replaced: the reseal says so in the log and never reports done.
//!
//! Not kept across a stop: the task's storage, so the sandbox's home (provider logins, the
//! daemon's `agent.db`) starts empty after a sleep. docs/cloud/README.md, "Isolated work".
//!
//! What AWS charges roll is the size the task runs at ([`fargate_size`] rounds a sandbox's up to
//! one Fargate has) at its on-demand ARM rates, plus ephemeral storage past the 20 GiB every task
//! gets; a stopped sandbox has no task, so it costs nothing.

use crate::fargate::{Fargate, Launch, container_override, fargate_size, FETCH};
use async_trait::async_trait;
use code_control::agents::sandbox::{BackendError, BackendState, EnvChange, HourlyCost, KeptPage, ResourceRates, SandboxBackend, SandboxSpec, Size, Tagged};
use code_review::secret::Sealer;
use object_store::path::Path as ObjPath;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, UpdateVersion};
use roll_keyring::{Reseal, Resealer as _};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

/// The group every sandbox task is started in.
pub const GROUP: &str = "roll-sandbox";
/// Where what a start needs is kept, apart from the bundles (which expire).
pub const KEPT: &str = "code/sandboxes/";
/// The sandbox image's user (`deploy/agent/Dockerfile`), who gets the env file.
const SANDBOX_UID: u32 = 10001;
/// Kept envs a reseal page looks at.
pub const RESEAL_PAGE: usize = 250;
/// The most a reseal reads of one kept env (an env is kilobytes): a bigger object stays as it is.
const KEPT_MAX: usize = 1 << 20;

pub fn task_name(sandbox_id: &str) -> String {
    format!("roll-{}", sandbox_id.replace('_', "-"))
}

fn sandbox_id(name: &str) -> Option<String> {
    let rest = name.strip_prefix("roll-sbx-")?;
    (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| format!("sbx_{rest}"))
}

/// AWS Fargate's on-demand Linux/ARM64 rates per hour (a vCPU, a GB of memory, a GB of ephemeral
/// storage past the 20 GiB every task has) in the regions roll cloud runs in, from AWS's price list
/// (`https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonECS/current/<region>/index.json`,
/// published 2026-11-25, read 2026-12-04). Elsewhere `ROLL_SANDBOX_RATES` says.
pub fn fargate_rates(region: &str) -> Option<ResourceRates> {
    let arm = |storage| ResourceRates { vcpu: 32_380_000, memory_gb: 3_560_000, disk_gb: storage, disk_gb_stopped: 0 };
    match region {
        "us-east-1" => Some(arm(111_000)),
        "eu-west-1" => Some(arm(122_000)),
        _ => None,
    }
}

/// What a start needs, kept sealed.
#[derive(Serialize, Deserialize)]
struct Kept {
    env: BTreeMap<String, String>,
    cpu: u32,
    memory_gb: u32,
    disk_gb: u32,
}

pub struct FargateSandboxes {
    fargate: Arc<Fargate>,
    template: String,
    sealer: Sealer,
    rates: ResourceRates,
    /// The task each sandbox started here last has (a fresh `RunTask` may not be listed yet).
    tasks: Mutex<HashMap<String, String>>,
}

fn transient(e: impl std::fmt::Display) -> BackendError {
    BackendError::Transient(e.to_string())
}

impl FargateSandboxes {
    /// `keys`: the deployment key, which seals what a start needs (its previous and next keys
    /// open too, while a rotation runs). `rates`: AWS's (`ROLL_SANDBOX_RATES`), needed outside the
    /// regions [`fargate_rates`] knows.
    pub fn new(fargate: Arc<Fargate>, keys: &roll_keyring::DeploymentKeys, rates: Option<ResourceRates>) -> anyhow::Result<FargateSandboxes> {
        let template = fargate.cfg.sandbox_task.clone().ok_or_else(|| anyhow::anyhow!("ROLL_SANDBOX_BACKEND=fargate needs ROLL_CODE_FARGATE_SANDBOX_TASK"))?;
        let sealer = Sealer::with_keys(keys).map_err(|e| anyhow::anyhow!("ROLL_SECRET_KEY: {e}"))?;
        let region = fargate.cfg.region.clone().or_else(|| fargate.cfg.endpoint.as_ref().map(|_| "us-east-1".to_string()));
        let rates = rates.or_else(|| region.as_deref().and_then(fargate_rates)).ok_or_else(|| {
            anyhow::anyhow!("roll has no Fargate rates for {}: set ROLL_SANDBOX_RATES to AWS's (sandboxes cost what AWS charges plus roll's markup)", region.as_deref().unwrap_or("this region (AWS_REGION is unset)"))
        })?;
        Ok(FargateSandboxes { fargate, template, sealer, rates, tasks: Mutex::default() })
    }

    fn kept_key(&self, sandbox_id: &str) -> ObjPath {
        ObjPath::from(format!("{KEPT}{sandbox_id}.sealed"))
    }

    fn scope(sandbox_id: &str) -> String {
        format!("fargate-sandbox:{sandbox_id}")
    }

    async fn keep(&self, spec: &SandboxSpec) -> Result<(), BackendError> {
        let mut env = spec.env.clone();
        code_control::agents::sandbox::without_injection(&mut env);
        let kept = Kept { env, cpu: spec.size.cpu, memory_gb: spec.size.memory_gb, disk_gb: spec.size.disk_gb };
        let json = serde_json::to_string(&kept).map_err(transient)?;
        let sealed = self.sealer.seal(&Self::scope(&spec.id), &json);
        self.fargate.s3().put(&self.kept_key(&spec.id), PutPayload::from(sealed.into_bytes())).await.map_err(transient)?;
        Ok(())
    }

    async fn kept(&self, sandbox_id: &str) -> Result<Kept, BackendError> {
        let r = match self.fargate.s3().get(&self.kept_key(sandbox_id)).await {
            Ok(r) => r,
            Err(object_store::Error::NotFound { .. }) => return Err(BackendError::Permanent("what this sandbox starts with is gone".into())),
            Err(e) => return Err(transient(e)),
        };
        let bytes = r.bytes().await.map_err(transient)?;
        let sealed = String::from_utf8(bytes.to_vec()).map_err(|_| BackendError::Permanent("unreadable".into()))?;
        let json = self.sealer.open(&Self::scope(sandbox_id), &sealed).map_err(|_| BackendError::Permanent("what this sandbox starts with doesn't open with ROLL_SECRET_KEY".into()))?;
        serde_json::from_str(&json).map_err(|_| BackendError::Permanent("unreadable".into()))
    }

    /// One kept env resealed if only an older key opens it, written only over the object read.
    async fn reseal_one(&self, at: &ObjPath, sandbox_id: &str, page: &mut KeptPage) -> Result<(), BackendError> {
        use futures::TryStreamExt as _;
        let s3 = self.fargate.s3();
        let got = match s3.get_opts(at, Default::default()).await {
            Ok(got) => got,
            Err(object_store::Error::NotFound { .. }) => return Ok(()),
            Err(e) => return Err(transient(e)),
        };
        let version = UpdateVersion { e_tag: got.meta.e_tag.clone(), version: got.meta.version.clone() };
        if got.meta.size > KEPT_MAX as u64 {
            page.unopened += 1;
            return Ok(());
        }
        let mut stream = got.into_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.try_next().await.map_err(transient)? {
            if bytes.len() + chunk.len() > KEPT_MAX {
                page.unopened += 1;
                return Ok(());
            }
            bytes.extend_from_slice(&chunk);
        }
        let new = match std::str::from_utf8(&bytes).map(|sealed| self.sealer.reseal((), &Self::scope(sandbox_id), sealed)) {
            Ok(Reseal::Current) => return Ok(()),
            Ok(Reseal::New(new)) => new,
            Ok(Reseal::Unopened) | Err(_) => {
                page.unopened += 1;
                return Ok(());
            }
        };
        if version.e_tag.is_none() && version.version.is_none() {
            return Err(BackendError::Permanent(NO_SWAP.into()));
        }
        let opts = PutOptions { mode: PutMode::Update(version), ..Default::default() };
        match s3.put_opts(at, PutPayload::from(new.into_bytes()), opts).await {
            Ok(_) => page.resealed += 1,
            // Written meanwhile (a start keeps what it starts with under the current key) or
            // deleted: theirs stands.
            Err(object_store::Error::Precondition { .. } | object_store::Error::NotFound { .. } | object_store::Error::AlreadyExists { .. }) => {}
            Err(object_store::Error::NotImplemented { .. }) => return Err(BackendError::Permanent(NO_SWAP.into())),
            Err(e) => return Err(transient(e)),
        }
        Ok(())
    }

    /// The task of `name` that's meant to run, if any: the one started here, else what ECS lists.
    async fn task(&self, name: &str) -> Result<Option<String>, BackendError> {
        let known = self.tasks.lock().get(name).cloned();
        if let Some(arn) = known {
            match self.fargate.describe(&arn).await.map_err(transient)? {
                Some(t) if t.desired_status() != Some("STOPPED") => return Ok(Some(arn)),
                _ => {
                    self.tasks.lock().remove(name);
                }
            }
        }
        Ok(self.fargate.list(Some(name)).await.map_err(transient)?.into_iter().next())
    }

    async fn launch(&self, sandbox_id: &str) -> Result<(), BackendError> {
        let name = task_name(sandbox_id);
        let mut kept = self.kept(sandbox_id).await?;
        // Kept before roll refused names that make programs load code: never handed over.
        code_control::agents::sandbox::without_injection(&mut kept.env);
        let bundle = format!("{name}-{}", crate::docker::random_suffix());
        self.fargate.upload(&bundle, kept.env, None, None).await.map_err(transient)?;
        let url = self.fargate.bundle_url(&bundle).await.map_err(transient)?;
        let (cpu, memory) = fargate_size(kept.cpu.max(1) as f64, kept.memory_gb.max(1) << 10);
        // Fargate gives 20 GiB unless asked; 21-200 when asked.
        let disk = (kept.disk_gb > 20).then(|| kept.disk_gb.min(200) as i32);
        let containers = vec![container_override(FETCH, Fargate::fetch_command(&url, "/roll/tree", Some(SANDBOX_UID)))];
        let launched = self
            .fargate
            .launch(Launch { name: &name, group: GROUP, task_def: &self.template, spot: false, cpu, memory, disk_gib: disk, containers, closed: None })
            .await;
        let arn = match launched {
            Ok(arn) => arn,
            Err(e) => {
                self.fargate.delete_bundle(&bundle).await;
                return Err(transient(format!("{e:#}")));
            }
        };
        self.tasks.lock().insert(name, arn.clone());
        // The bundle goes once `fetch` has it (or the task stopped).
        let fargate = self.fargate.clone();
        tokio::spawn(async move {
            let fetched = tokio::time::timeout(
                Duration::from_secs(900),
                fargate.wait(&arn, |t| t.containers().iter().any(|c| c.name() == Some(FETCH) && c.exit_code().is_some())),
            )
            .await;
            if fetched.is_err() {
                warn!(task = %arn, "a sandbox's fetch took over 15 minutes; deleting its bundle");
            }
            fargate.delete_bundle(&bundle).await;
        });
        Ok(())
    }

    async fn stop_all(&self, name: &str, reason: &str) -> Result<(), BackendError> {
        let known = self.tasks.lock().remove(name);
        if let Some(arn) = known {
            self.fargate.stop_task(&arn, reason).await;
        }
        for arn in self.fargate.list(Some(name)).await.map_err(transient)? {
            self.fargate.stop_task(&arn, reason).await;
        }
        Ok(())
    }
}

/// Why nothing kept is resealed on a bucket that can't replace an object only while it's unchanged.
const NO_SWAP: &str = "the sandbox bucket can't replace an object only while it's the one read (S3 If-Match; object_store's conditional_put is disabled): what sandboxes start with stays sealed with the previous deployment key";

fn check(name: &str) -> Result<String, BackendError> {
    sandbox_id(name).ok_or_else(|| BackendError::Permanent(format!("{name:?} isn't a sandbox task")))
}

#[async_trait]
impl SandboxBackend for FargateSandboxes {
    fn name(&self) -> &'static str {
        "fargate"
    }

    /// A task's home is fresh every start (nothing is kept across a stop), so no older image's
    /// single user ever wrote the home a two-user one lays out.
    async fn two_users(&self) -> bool {
        true
    }

    fn hourly_cost(&self, size: &Size) -> HourlyCost {
        let (cpu, memory_mb) = fargate_size(size.cpu.max(1) as f64, size.memory_gb.max(1) << 10);
        // As `launch` asks: 20 GiB unless more, at most 200.
        let storage = if size.disk_gb > 20 { size.disk_gb.min(200) as i64 - 20 } else { 0 };
        let r = &self.rates;
        HourlyCost { running: r.vcpu * cpu as i64 / 1024 + r.memory_gb * memory_mb as i64 / 1024 + r.disk_gb * storage, stopped: 0 }
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        let name = task_name(&spec.id);
        if self.task(&name).await?.is_some() {
            return Ok(name);
        }
        self.keep(spec).await?;
        self.launch(&spec.id).await?;
        Ok(name)
    }

    async fn find(&self, sandbox_id: &str) -> Result<Option<String>, BackendError> {
        let name = task_name(sandbox_id);
        Ok(self.task(&name).await?.map(|_| name))
    }

    async fn tagged(&self) -> Result<Vec<Tagged>, BackendError> {
        let arns = self.fargate.list(None).await.map_err(transient)?;
        let tasks = self.fargate.describe_all(&arns).await.map_err(transient)?;
        Ok(tasks
            .iter()
            .filter(|t| t.group() == Some(GROUP))
            .filter_map(|t| {
                let name = t.started_by()?;
                Some(Tagged { backend_id: name.to_string(), sandbox_id: sandbox_id(name)? })
            })
            .collect())
    }

    async fn status(&self, backend_id: &str) -> Result<BackendState, BackendError> {
        check(backend_id)?;
        let Some(arn) = self.task(backend_id).await? else { return Ok(BackendState::Stopped) };
        let Some(t) = self.fargate.describe(&arn).await.map_err(transient)? else { return Ok(BackendState::Stopped) };
        Ok(match t.last_status().unwrap_or("") {
            "PROVISIONING" | "PENDING" | "ACTIVATING" => BackendState::Creating,
            "RUNNING" => BackendState::Running,
            "STOPPED" if t.stop_code().is_some_and(|c| c.as_str() == "TaskFailedToStart") => {
                BackendState::Failed(t.stopped_reason().unwrap_or("the task failed to start").to_string())
            }
            "STOPPED" => BackendState::Stopped,
            _ => BackendState::Busy,
        })
    }

    async fn start(&self, backend_id: &str) -> Result<(), BackendError> {
        let id = check(backend_id)?;
        if self.task(backend_id).await?.is_some() {
            return Ok(());
        }
        self.launch(&id).await
    }

    /// What it starts with, with `change` made, kept in place of the old, then a fresh task.
    async fn start_with(&self, backend_id: &str, _spec: &SandboxSpec, change: &EnvChange) -> Result<bool, BackendError> {
        let id = check(backend_id)?;
        let mut kept = self.kept(&id).await?;
        change.apply(&mut kept.env);
        let json = serde_json::to_string(&kept).map_err(transient)?;
        let sealed = self.sealer.seal(&Self::scope(&id), &json);
        self.fargate.s3().put(&self.kept_key(&id), PutPayload::from(sealed.into_bytes())).await.map_err(transient)?;
        self.stop_all(backend_id, "roll: the sandbox starts with its copied secrets read again").await?;
        self.launch(&id).await?;
        Ok(true)
    }

    async fn stop(&self, backend_id: &str) -> Result<(), BackendError> {
        check(backend_id)?;
        self.stop_all(backend_id, "roll: the sandbox stopped").await
    }

    async fn delete(&self, backend_id: &str) -> Result<(), BackendError> {
        let id = check(backend_id)?;
        self.stop_all(backend_id, "roll: the sandbox was deleted").await?;
        match self.fargate.s3().delete(&self.kept_key(&id)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(transient(e)),
        }
    }

    /// A page of the kept envs after `after` (S3 lists keys in order), each that only an older
    /// key opens sealed again with the current one.
    async fn reseal_kept(&self, after: Option<&str>) -> Result<Option<KeptPage>, BackendError> {
        use futures::{StreamExt as _, TryStreamExt as _};
        let s3 = self.fargate.s3();
        let prefix = ObjPath::from(KEPT.trim_end_matches('/'));
        let listed: Vec<object_store::ObjectMeta> = match after {
            Some(a) => s3.list_with_offset(Some(&prefix), &ObjPath::from(a)),
            None => s3.list(Some(&prefix)),
        }
        .take(RESEAL_PAGE)
        .try_collect()
        .await
        .map_err(transient)?;
        let mut page = KeptPage::default();
        for meta in &listed {
            let name = meta.location.filename().unwrap_or_default();
            let Some(id) = name.strip_suffix(".sealed") else { continue };
            self.reseal_one(&meta.location, id, &mut page).await?;
        }
        if listed.len() == RESEAL_PAGE {
            page.last = listed.last().map(|m| m.location.to_string());
        }
        Ok(Some(page))
    }
}
