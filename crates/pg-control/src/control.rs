//! Control logic: projects, branches, endpoints, wake-on-connect and suspend.

use crate::compute::{DockerDriver, RunSpec, clone_dir, has_cluster};
use crate::config::Config;
use crate::driver::Driver;
use crate::engine::{EngineDriver, EngineSpec, prefix};
use crate::history::Target;
use crate::ids::{new_id, new_password, now};
use crate::store::{Branch, ComputeAnswers, Endpoint, EndpointState, LocalState, Project, READ_ONLY, READ_WRITE, Store};
use pg_proxy::decoy::{Answers, Decoy};
use pg_proxy::{Path, RouteError, Router};
use pg_storage::Objects;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Where a project's computes dial a relay out ([`Control::open_egress`]): its name on the
/// project's network, and its address there (for a connection that names the far side's own
/// host for TLS: `host` that, `hostaddr` this).
#[derive(Clone, Debug)]
pub struct Egress {
    pub host: String,
    pub addr: IpAddr,
}

#[derive(Debug, Error)]
pub enum ControlError {
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(String),
    /// Its compute sleeps, and whoever asked didn't want it woken.
    #[error("{0}")]
    Asleep(String),
    /// The database can't answer right now (a lock, or it ran out of time).
    #[error("{0}")]
    Busy(String),
    /// Another node's to do, or nobody's right now ([`crate::cluster`]).
    #[error("{0}")]
    Elsewhere(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, ControlError>;

pub struct Control {
    pub config: Config,
    pub store: Store,
    pub driver: Driver,
    pub objects: Objects,
    connections: Mutex<HashMap<String, usize>>,
    /// Serialises start/stop/branch operations per endpoint.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// WAL safekeepers of running primaries, by branch.
    pub(crate) receivers: Mutex<HashMap<String, JoinHandle<()>>>,
    /// Branches with a base backup in progress.
    pub(crate) backups: Mutex<HashSet<String>>,
    /// How long each endpoint's compute took to start last from local data (a decoy's refusal
    /// waits as long).
    starts: Mutex<HashMap<String, Duration>>,
    /// Who hears of a decoy role's logins.
    decoy_listeners: Mutex<Vec<Arc<DecoyListener>>>,
    /// What each compute image answers before a password (decoy roles), by image reference.
    known: Mutex<HashMap<String, Known>>,
    /// Held while an image's answers are learned, by image reference.
    learning: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// This process's name in claims on learning an image.
    holder: String,
    /// Endpoints whose running compute's pooler can log clients in: the lookup it calls
    /// ([`crate::roles::POOLER_SQL`]) is there. Cleared at each start.
    pooler_ready: Mutex<HashSet<String>>,
    /// When each endpoint's pooled traffic last moved its last activity ([`Control::touch`]).
    touched: Mutex<HashMap<String, std::time::Instant>>,
    /// Whether an image runs a pooler, for images pinned by digest (which can't move).
    image_pools: Mutex<HashMap<String, bool>>,
    /// What an engine's branch holds in object storage, by branch, as of its last activity
    /// ([`Control::stored_bytes`]).
    pub(crate) sizes: Mutex<HashMap<String, (String, i64, u64)>>,
    /// Whether a project is at home in a workspace project ([`Control::set_homed`]): there its
    /// owner role is a member's to hold, so the operator's SQL never runs as the superuser.
    homed: std::sync::OnceLock<HomedFn>,
    pub(crate) fleet: crate::cluster::Fleet,
}

/// [`Control::set_homed`]'s answer: whether project `id` is at home in a workspace project (an
/// error counts as yes).
pub type HomedFn = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// A compute image's answers as learned from `image_id`: `None` when the decoy can't match them.
struct Known {
    image_id: String,
    answers: Option<Arc<Answers>>,
}

type DecoyListener = dyn Fn(&DecoyLogin) + Send + Sync;

/// A decoy role's login (roll secrets' Postgres decoys), refused by the proxy. Names and the
/// address, never what the client sent.
#[derive(Clone, Debug)]
pub struct DecoyLogin {
    pub project_id: String,
    pub endpoint_id: String,
    pub role: String,
    pub peer: Option<IpAddr>,
    /// Unix ms.
    pub at: i64,
}

/// A decoy role as made.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DecoyRole {
    pub role: String,
    /// The project's root branch's primary, where the role was made.
    pub endpoint_id: String,
}

/// How long a claim on learning an image lasts (a throwaway compute's start and the probes).
const CLAIM_S: i64 = 600;

/// A compute's start when none was measured on this node yet (a decoy's refusal waits as long).
const START_DEFAULT: Duration = Duration::from_millis(1500);

pub const SUPPORTED_VERSIONS: [u32; 3] = [16, 17, 18];

/// The project's superuser on its computes (`POSTGRES_USER`): roll's own SQL, the operator's
/// where tenants may hold it, and the project's `connection_uri`.
pub const SUPERUSER: &str = "roll";

const READY_TIMEOUT: Duration = Duration::from_secs(90);
/// Restores replay WAL before accepting connections.
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(1800);

impl Control {
    pub async fn new(mut config: Config) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(config.home.join("data"))?;
        if config.internal_token.is_empty() {
            let path = config.home.join("internal_token");
            config.internal_token = match std::fs::read_to_string(&path) {
                Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
                _ => {
                    let t = new_password();
                    std::fs::write(&path, &t)?;
                    t
                }
            };
        }
        let store = match &config.database {
            Some((target, options)) => Store::open(target, options.clone())?,
            None => Store::on(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(config.home.join("state.db")), "postgres")?)?,
        };
        // (An engine's commits are only as safe as a write to a local directory here is.)
        let objects = match config.engine {
            Some(_) => Objects::new_durable(&config.storage)?,
            None => Objects::new(&config.storage)?,
        };
        let driver = match &config.engine {
            Some(bin) => Driver::Engine(EngineDriver::new(bin, &config.home, objects.clone())?),
            None => Driver::Docker(DockerDriver::new(&config.home, crate::compute::WalRoute::new(&config.home, &config.internal_url)?, config.compute_networks).await?),
        };
        let control = Arc::new(Self {
            pooler_ready: Mutex::default(),
            touched: Mutex::default(),
            image_pools: Mutex::default(),
            sizes: Mutex::default(),
            homed: std::sync::OnceLock::new(),
            fleet: Default::default(),
            config,
            store,
            driver,
            objects,
            connections: Mutex::default(),
            locks: Mutex::default(),
            receivers: Mutex::default(),
            backups: Mutex::default(),
            starts: Mutex::default(),
            decoy_listeners: Mutex::default(),
            known: Mutex::default(),
            learning: Mutex::default(),
            holder: new_id("node"),
        });
        if let Driver::Docker(d) = &control.driver
            && let Some(socket) = d.wal.socket()
        {
            crate::api::serve_wal(control.clone(), &socket)?;
        }
        // No decoy's login should wait for its image's answers: learn them now, in the background.
        if control.config.learn_answers_at_start && control.driver.engine().is_none() {
            for v in SUPPORTED_VERSIONS {
                tokio::spawn(control.clone().learn_ahead(control.config.image(v), v));
            }
        }
        Ok(control)
    }

    pub(crate) fn lock(&self, endpoint_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap().entry(endpoint_id.to_string()).or_default().clone()
    }

    pub fn connections(&self, endpoint_id: &str) -> usize {
        self.connections.lock().unwrap().get(endpoint_id).copied().unwrap_or(0)
    }

    /// Tell the control plane which projects are at home in a workspace project (rolld, once the
    /// workspace is open). A project there has members (docs/members.md), and a project admin
    /// holds its owner role, which can plant what the superuser would run (a database's
    /// `search_path`, a view's function, an `ENABLE ALWAYS` trigger): so its SQL from the operator
    /// or a roll admin runs as the branch's own role ([`SqlAs::AppOwner`]), as on roll's hosted
    /// fleet, never as the superuser. Set once; later calls are ignored.
    pub fn set_homed(&self, f: HomedFn) {
        let _ = self.homed.set(f);
    }

    /// Whether project `id` is at home in a workspace project ([`Control::set_homed`]); none set
    /// (a control plane alone, its tests) is no.
    pub fn is_homed(&self, id: &str) -> bool {
        self.homed.get().is_some_and(|f| f(id))
    }

    /// The endpoint's connection string as the project's superuser; where tenants never hold it
    /// ([`crate::Config::tenant_superuser`] off), only where the endpoint is (no role, no
    /// password), since the proxy refuses the superuser's logins: a branch's own role signs in
    /// with its `app_connection_uri`.
    ///
    /// The superuser's login is there only when `superuser` too: the caller decides it for whoever
    /// asked (a person who isn't roll's admin never holds it: `api::superuser`), so there's no way
    /// to the string without that decision.
    pub fn connection_uri_as(&self, project: &Project, endpoint_id: &str, superuser: bool) -> String {
        let login = if superuser && self.config.tenant_superuser { format!("{SUPERUSER}:{}@", project.password) } else { String::new() };
        match &self.config.public_domain {
            Some(domain) => format!("postgres://{login}{endpoint_id}.{domain}:{}/main?sslmode=require", self.config.public_port),
            None => format!("postgres://{login}{}:{}/main?options=endpoint%3D{endpoint_id}&sslmode=disable", self.config.public_host, self.config.public_port),
        }
    }

    /// The connection string of a branch's own role, when it has one (`roles.rs`).
    pub fn app_connection_uri(&self, branch: &Branch, endpoint_id: &str) -> Option<String> {
        let password = branch.app_password.as_ref()?;
        Some(match &self.config.public_domain {
            Some(domain) => format!("postgres://{}:{password}@{endpoint_id}.{domain}:{}/main?sslmode=require", branch.id, self.config.public_port),
            None => format!(
                "postgres://{}:{password}@{}:{}/main?options=endpoint%3D{endpoint_id}&sslmode=disable",
                branch.id, self.config.public_host, self.config.public_port
            ),
        })
    }

    /// Give a branch a role of its own (idempotent: the same password once it has one), made on
    /// the branch's compute; again after anything that replaces its data (a reset, a restore), and
    /// whenever it should take what was made since as the superuser. The root branch's is what
    /// roll apps' link hands out. The password is kept only once the role has it, so a branch
    /// with one has had its role made; two calls at once make it one after the other.
    pub async fn ensure_app_role(self: &Arc<Self>, project_id: &str, branch_id: &str) -> Result<Branch> {
        let id = self.branch_in(project_id, branch_id)?.id;
        let lock = self.lock(&format!("app-role:{id}"));
        let _held = lock.lock().await;
        let branch = self.branch_in(project_id, &id)?;
        let password = branch.app_password.clone().unwrap_or_else(crate::ids::new_password);
        let ep = self.store.endpoint_for_branch(&branch.id)?.ok_or_else(|| ControlError::NotFound("primary endpoint".into()))?;
        // An ancestor's role came with the branch's copy and owns the tables there: this one takes
        // them. Only a branch's role that is in this data is found; none is a superuser.
        let others: Vec<String> = self.store.branches(&branch.project_id)?.into_iter().filter(|b| b.id != branch.id && b.app_password.is_some()).map(|b| b.id).collect();
        self.query(&ep.id, &crate::roles::role_sql(&branch.id, &password, &others, &self.config.internal_token), SqlAs::Internal).await?;
        if branch.app_password.is_none() {
            self.store.set_app_password(&branch.id, &password)?;
        }
        self.branch_in(project_id, &branch.id)
    }

    /// A new password for the branch's role (its URL leaked: `POST …/app-role {"rotate": true}`,
    /// roll apps' link rotation): the branch, with it; the password it replaced (what puts it
    /// back, [`Control::swap_app_password`]); and the compute's clock once the role had the new
    /// one. Sessions already open stay open, as Postgres keeps
    /// them: [`Control::end_app_sessions`] ends them once nothing should run with the old one. A
    /// branch with no role yet is a conflict: `ensure_app_role` makes one.
    pub async fn rotate_app_role(self: &Arc<Self>, project_id: &str, branch_id: &str) -> Result<(Branch, String, i64)> {
        let id = self.branch_in(project_id, branch_id)?.id;
        let lock = self.lock(&format!("app-role:{id}"));
        let _held = lock.lock().await;
        let branch = self.branch_in(project_id, &id)?;
        let Some(old) = branch.app_password.clone() else {
            return Err(ControlError::Conflict(format!("branch {id} has no role of its own to rotate: POST …/app-role makes one")));
        };
        let at = self.repassword(&branch, &new_password()).await?;
        Ok((self.branch_in(project_id, &id)?, old, at))
    }

    /// The branch's role's password `from` (the one kept now) replaced by `to`: a rotation put
    /// back (roll apps' redeploy failed). `None` when the kept one isn't `from` (it moved on):
    /// nothing changes. Otherwise the compute's clock once the role has `to`, as
    /// [`Control::rotate_app_role`]'s.
    pub async fn swap_app_password(self: &Arc<Self>, project_id: &str, branch_id: &str, from: &str, to: &str) -> Result<Option<i64>> {
        let id = self.branch_in(project_id, branch_id)?.id;
        let lock = self.lock(&format!("app-role:{id}"));
        let _held = lock.lock().await;
        let branch = self.branch_in(project_id, &id)?;
        if branch.app_password.as_deref() != Some(from) {
            return Ok(None);
        }
        self.repassword(&branch, to).await.map(Some)
    }

    /// Give the branch's role `to`, its `app-role:` lock held: set on the compute first, as roll's
    /// own SQL (catalog names only, no trigger; then the statements that set a password are
    /// forgotten, [`crate::roles::FORGET_PASSWORDS`]), and kept only once the role has it, as
    /// [`Control::ensure_app_role`] does. A crash in between leaves the role with `to` and roll
    /// with the old one, which the next `ensure_app_role` (each deploy runs it) puts back. The
    /// compute's clock once the role has `to`, in unix ms: a session that began before then may
    /// have logged in with the old one.
    async fn repassword(self: &Arc<Self>, branch: &Branch, to: &str) -> Result<i64> {
        let ep = self.store.endpoint_for_branch(&branch.id)?.ok_or_else(|| ControlError::NotFound("primary endpoint".into()))?;
        let quote = |v: &str| format!("'{}'", v.replace('\'', "''"));
        let sql = format!(
            "{}DO $roll$ BEGIN EXECUTE format('ALTER ROLE %I PASSWORD %L', {}::text, {}::text); END $roll$; {}",
            crate::roles::NO_TRIGGERS,
            quote(&branch.id),
            quote(&crate::roles::app_verifier(&branch.id, to, &self.config.internal_token)),
            crate::roles::FORGET_PASSWORDS
        );
        self.query(&ep.id, &sql, SqlAs::Internal).await?;
        self.store.set_app_password(&branch.id, to)?;
        // Read after the change committed: a login from then on needs `to`. (The compute runs on
        // this node: its clock is this one's, which answers if the compute can't.)
        let at = self.query(&ep.id, "SELECT (extract(epoch FROM pg_catalog.clock_timestamp()) * 1000)::bigint", SqlAs::Internal).await.ok();
        let at = at.as_ref().and_then(|r| r.last()).and_then(|r| r.rows.first()).and_then(|r| r.first().cloned().flatten()).and_then(|v| v.parse::<i64>().ok());
        Ok(at.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)))
    }

    /// End the sessions of the branch's role that began after `after` (if given) and before
    /// `before` (unix ms, the compute's clock; [`Control::swap_app_password`]): what logged in with
    /// a password it no longer has. On every running endpoint of the branch (its replicas take
    /// the password from the primary); one that isn't running has none. On a compute with a
    /// pooler, its clients of the role that connected then are ended too (`KILL_CLIENT`), to the
    /// second (PgBouncer's resolution): one that logged in during the second of the bound is
    /// ended as well, and logs in again. The pooler's own server connections are the role's
    /// sessions too, but stay: they're the socket's (no client address), and a new login's keys
    /// open new ones. How many were ended.
    pub async fn end_app_sessions(self: &Arc<Self>, project_id: &str, branch_id: &str, after: Option<i64>, before: i64) -> Result<u64> {
        let branch = self.branch_in(project_id, branch_id)?;
        let since = after.map(|a| format!(" AND backend_start >= pg_catalog.to_timestamp({a}::float8 / 1000)")).unwrap_or_default();
        let sql = format!(
            "SELECT count(pg_catalog.pg_terminate_backend(pid)) FROM pg_catalog.pg_stat_activity WHERE usename = '{}' AND client_addr IS NOT NULL \
             AND backend_start < pg_catalog.to_timestamp({before}::float8 / 1000){since}",
            branch.id.replace('\'', "''")
        );
        // Every endpoint's direct sessions are ended, then its pooler's clients, whatever fails on
        // another: the first failure is returned after.
        let (mut ended, mut failed) = (0, None);
        for ep in self.store.endpoints(&branch.project_id)?.into_iter().filter(|e| e.branch_id == branch.id) {
            if ep.state != EndpointState::Running {
                continue;
            }
            match self.query(&ep.id, &sql, SqlAs::Internal).await {
                Ok(r) => ended += r.last().and_then(|r| r.rows.first()).and_then(|r| r.first().cloned().flatten()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
                Err(e) => drop(failed.get_or_insert(e)),
            }
            if ep.pooled_port.is_some() {
                let (from, to) = (after.map(|a| a.div_euclid(1000)), before.div_euclid(1000));
                let pooled = async {
                    let mut n = 0;
                    for c in self.driver.pooler_clients(&ep.id).await? {
                        if c.user == branch.id && c.connected <= to && from.is_none_or(|f| c.connected >= f) {
                            self.driver.kill_pooler_client(&ep.id, c.id).await?;
                            n += 1;
                        }
                    }
                    Ok::<_, anyhow::Error>(n)
                };
                match pooled.await {
                    Ok(n) => ended += n,
                    Err(e) => drop(failed.get_or_insert(ControlError::Internal(e))),
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(ended),
        }
    }

    pub(crate) fn project_or_404(&self, id: &str) -> Result<Project> {
        self.store.project(id)?.ok_or_else(|| ControlError::NotFound(format!("project {id}")))
    }

    pub fn endpoint_or_404(&self, id: &str) -> Result<Endpoint> {
        self.store.endpoint(id)?.ok_or_else(|| ControlError::NotFound(format!("endpoint {id}")))
    }

    /// A branch of `project_id` by id or name.
    pub fn branch_in(&self, project_id: &str, key: &str) -> Result<Branch> {
        self.store
            .branch(key)?
            .filter(|b| b.project_id == project_id)
            .or(self.store.branch_by_name(project_id, key)?)
            .ok_or_else(|| ControlError::NotFound(format!("branch {key}")))
    }

    /// Current local data directory of a branch's primary.
    pub fn branch_path(&self, b: &Branch) -> std::path::PathBuf {
        self.config.data_path(b.dir_name())
    }

    /// Current local data directory of a replica.
    pub fn replica_path(&self, e: &Endpoint) -> std::path::PathBuf {
        self.config.replica_path(e.dir_name())
    }

    /// What computes of `pg_version` run, by reference.
    pub fn image(&self, pg_version: u32) -> String {
        match self.driver.engine() {
            Some(e) => e.image.clone(),
            None => self.config.image(pg_version),
        }
    }

    /// The major versions a project can have.
    pub fn versions(&self) -> &'static [u32] {
        match self.driver.engine() {
            Some(_) => &[18],
            None => &SUPPORTED_VERSIONS,
        }
    }

    fn shared_buffers_mb(&self, ep: &Endpoint) -> u64 {
        self.config.mem_mb(ep.min_cu) / 4
    }

    // ── compute lifecycle ──

    /// Ensure the endpoint's compute is running and return its address.
    pub async fn ensure_running(self: &Arc<Self>, endpoint_id: &str) -> Result<SocketAddr> {
        let held = self.hold(&self.endpoint_or_404(endpoint_id)?.project_id).await?;
        let lock = self.lock(endpoint_id);
        let _held = lock.lock().await;
        let ep = self.endpoint_or_404(endpoint_id)?;
        if ep.state == EndpointState::Running
            && let Some(port) = ep.host_port
        {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            // Cheap liveness probe; a compute that died underneath us gets restarted below.
            let up = match self.driver.engine() {
                // (Its port may be another compute's by now.)
                Some(e) => e.ports(endpoint_id).is_some_and(|p| p.direct == port),
                None => crate::compute::answers(port).await,
            };
            if up {
                self.store.touch_endpoint(endpoint_id)?;
                return Ok(addr);
            }
            warn!(endpoint = endpoint_id, "compute marked running but unreachable; restarting");
            self.store.close_segment(endpoint_id)?;
        }
        let project = self.project_or_404(&ep.project_id)?;
        let branch = self.store.branch(&ep.branch_id)?.ok_or_else(|| ControlError::NotFound(ep.branch_id.clone()))?;
        let started = std::time::Instant::now();
        // A start from local data, as most are: not initdb's, a restore's or a new replica's.
        let ordinary = self.driver.engine().is_some() || match ep.is_primary() {
            true => has_cluster(&self.branch_path(&branch), project.pg_version) && !branch.pending_recovery,
            false => has_cluster(&self.replica_path(&ep), project.pg_version),
        };
        self.store.set_endpoint_state(endpoint_id, EndpointState::Starting, None)?;
        self.pooler_ready.lock().unwrap().remove(endpoint_id);

        let result = async {
            let cu = ep.cu.clamp(ep.min_cu, ep.max_cu);
            if let Some(engine) = self.driver.engine() {
                let spec = EngineSpec {
                    endpoint_id,
                    prefix: prefix(branch.dir_name()),
                    password: &project.password,
                    mem_mb: self.config.mem_mb(ep.max_cu),
                    history: Duration::from_secs(project.history_retention_s.max(0) as u64),
                };
                return Ok((engine.run(&spec, READY_TIMEOUT).await?, cu));
            }
            let (data_dir, recover, slow) = if ep.is_primary() {
                let (dir, recover) = self.hydrate(&branch, &project).await?;
                (dir, recover, recover)
            } else {
                let mut dir = self.replica_path(&ep);
                let fresh = !has_cluster(&dir, project.pg_version);
                if fresh {
                    let primary = self
                        .store
                        .endpoint_for_branch(&branch.id)?
                        .ok_or_else(|| ControlError::NotFound("primary endpoint".into()))?;
                    let conninfo = self.primary_conninfo(&primary, &project, &ep.id);
                    let name = new_id(&ep.id);
                    let fresh_dir = self.config.replica_path(&name);
                    if let Err(e) = self.restore_into(&fresh_dir, &project, &branch.id, Target::Latest, Some(&conninfo)).await {
                        let _ = std::fs::remove_dir_all(&fresh_dir);
                        return Err(e);
                    }
                    self.store.set_endpoint_data_dir(&ep.id, &name)?;
                    let _ = std::fs::remove_dir_all(&dir);
                    dir = fresh_dir;
                }
                (dir, false, fresh)
            };
            let spec = RunSpec {
                endpoint_id,
                project_id: &project.id,
                image: self.config.image(project.pg_version),
                pg_version: project.pg_version,
                data_dir: &data_dir,
                password: &project.password,
                cpus: cu,
                mem_mb: self.config.mem_mb(cu),
                shared_buffers_mb: self.shared_buffers_mb(&ep),
                cache_mb: self.config.mem_mb(ep.max_cu) * 3 / 4,
                pooler: self.config.pool_settings(cu),
            };
            let ports = self.driver.docker("PostgreSQL")?.run(&spec, if slow { RECOVERY_TIMEOUT } else { READY_TIMEOUT }).await?;
            let port = ports.direct;
            if recover {
                self.finish_recovery(port, &project.password, project.pg_version).await?;
                self.store.set_pending_recovery(&branch.id, false)?;
            }
            if ep.is_primary() {
                self.store.set_local_state(&branch.id, LocalState::Local)?;
                self.start_receiver(&ep, port, &project.password);
            }
            Ok::<_, ControlError>((ports, cu))
        }
        .await;

        match result {
            Ok((ports, cu)) => {
                let port = ports.direct;
                if let Some(guard) = held {
                    self.reside(&ep.project_id, endpoint_id, guard);
                    if !self.runs(&ep.project_id) {
                        return Err(ControlError::Elsewhere(format!("project {} moved to another node meanwhile; try again", ep.project_id)));
                    }
                }
                self.store.set_endpoint_state(endpoint_id, EndpointState::Running, Some(ports))?;
                self.store.set_endpoint_cu(endpoint_id, cu)?;
                self.store.open_segment(endpoint_id, &ep.project_id, cu)?;
                self.store.touch_endpoint(endpoint_id)?;
                if ordinary {
                    self.starts.lock().unwrap().insert(endpoint_id.to_string(), started.elapsed());
                }
                tokio::spawn(self.clone().check_answers(endpoint_id.to_string(), self.image(project.pg_version), project.pg_version, port));
                info!(endpoint = endpoint_id, ms = started.elapsed().as_millis() as u64, "compute started");
                Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            }
            Err(e) => {
                warn!(endpoint = endpoint_id, error = %e, "compute failed to start");
                let _ = self.driver.stop(endpoint_id).await;
                // (Another node's by now, it may run there.)
                if self.runs(&ep.project_id) {
                    self.store.set_endpoint_state(endpoint_id, EndpointState::Suspended, None)?;
                }
                Err(e)
            }
        }
    }

    /// Stop an endpoint's compute. Its pooler's clients are disconnected with it: one in a query
    /// gets Postgres' `57P01` (fast shutdown), an idle one a closed connection (`08006`), and the
    /// next connection wakes the compute.
    pub async fn suspend(&self, endpoint_id: &str) -> Result<()> {
        let lock = self.lock(endpoint_id);
        let _held = lock.lock().await;
        let ep = self.endpoint_or_404(endpoint_id)?;
        self.pooler_ready.lock().unwrap().remove(endpoint_id);
        if self.runs(&ep.project_id) {
            self.keep_schema(&ep).await;
        }
        self.driver.stop(endpoint_id).await?;
        if ep.is_primary() {
            // A clean shutdown streams its final WAL to the safekeeper before the socket closes.
            self.stop_receiver(&ep.branch_id).await;
        }
        // (Another node's by now, it may run there.)
        if !self.runs(&ep.project_id) {
            return Ok(());
        }
        self.store.set_endpoint_state(endpoint_id, EndpointState::Suspended, None)?;
        self.store.close_segment(endpoint_id)?;
        info!(endpoint = endpoint_id, "compute suspended");
        Ok(())
    }

    /// Stop every engine of this node, whole: it's going away.
    pub async fn stop_engines(&self) {
        let Some(engine) = self.driver.engine() else { return };
        for ep in self.local_endpoints().unwrap_or_default() {
            if engine.ports(&ep.id).is_some()
                && let Err(e) = self.suspend(&ep.id).await
            {
                warn!(endpoint = %ep.id, error = %e, "stopping a compute failed");
            }
        }
        engine.stop_all().await;
    }

    /// Live resize of a running compute (autoscaler and API): CPU and memory, no restart.
    pub async fn resize(&self, ep: &Endpoint, cu: f64) -> Result<()> {
        let lock = self.lock(&ep.id);
        let _held = lock.lock().await;
        let current = self.endpoint_or_404(&ep.id)?;
        if current.state == EndpointState::Running {
            if cu < current.cu
                && let Some(used) = self.driver.memory_in_use(&ep.id).await
                && used as f64 > self.config.mem_mb(cu) as f64 * 1024.0 * 1024.0 * 0.8
            {
                return Ok(()); // would squeeze the working set; stay at this size
            }
            self.driver.set_size(&ep.id, cu, self.config.mem_mb(cu)).await?;
            self.store.open_segment(&ep.id, &ep.project_id, cu)?;
        }
        self.store.set_endpoint_cu(&ep.id, cu)?;
        // The compute runs and is metered at its new size already; its pooler follows, and one that
        // missed it stays at the old size until the next resize or start.
        if current.state == EndpointState::Running
            && current.pooled_port.is_some()
            && let Some(settings) = self.config.pool_settings(cu)
            && let Err(e) = self.driver.set_pool_size(&ep.id, settings).await
        {
            warn!(endpoint = %ep.id, error = %e, "the compute's pooler kept its old size");
        }
        Ok(())
    }

    pub async fn update_endpoint(
        &self,
        endpoint_id: &str,
        min_cu: Option<f64>,
        max_cu: Option<f64>,
        suspend_timeout_s: Option<i64>,
    ) -> Result<Endpoint> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        let min = min_cu.unwrap_or(ep.min_cu);
        let max = max_cu.unwrap_or(ep.max_cu);
        let timeout = suspend_timeout_s.unwrap_or(ep.suspend_timeout_s);
        if !(0.25..=64.0).contains(&min) || max < min || max > 64.0 {
            return Err(ControlError::Invalid("need 0.25 <= min_cu <= max_cu <= 64".into()));
        }
        if timeout < 0 {
            return Err(ControlError::Invalid("suspend_timeout_s must be >= 0 (0 = never)".into()));
        }
        self.store.update_endpoint_settings(endpoint_id, min, max, timeout)?;
        let updated = self.endpoint_or_404(endpoint_id)?;
        if (updated.cu - ep.cu).abs() > f64::EPSILON {
            self.resize(&ep, updated.cu).await?;
        }
        Ok(updated)
    }

    // ── projects & branches ──

    pub async fn create_project(self: &Arc<Self>, name: &str, pg_version: Option<u32>) -> Result<Project> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err(ControlError::Invalid("name must be 1-64 characters".into()));
        }
        let pg_version = pg_version.unwrap_or(self.config.default_pg_version);
        if !self.versions().contains(&pg_version) {
            return Err(ControlError::Invalid(format!("pg_version must be one of {:?}", self.versions())));
        }
        let project = Project {
            id: self.new_project_id(),
            name: name.into(),
            pg_version,
            region: "local".into(),
            password: new_password(),
            created_at: now(),
            history_retention_s: self.config.defaults.history_retention_s,
        };
        self.store.insert_project(&project)?;
        let branch = Branch {
            id: new_id("br"),
            project_id: project.id.clone(),
            name: "main".into(),
            parent_id: None,
            created_at: now(),
            local_state: LocalState::Local,
            pending_recovery: false,
            parent_at: None,
            data_dir: None,
            app_password: None,
        };
        self.store.insert_branch(&branch)?;
        let ep = self.insert_endpoint(&project.id, &branch.id, READ_WRITE)?;

        // Run initdb (and the first base backup) in the background so the first connection is fast.
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.ensure_running(&ep.id).await;
        });
        Ok(project)
    }

    pub async fn set_history_retention(&self, project_id: &str, seconds: i64) -> Result<Project> {
        if !(3600..=90 * 86_400).contains(&seconds) {
            return Err(ControlError::Invalid("history_retention_s must be between 1 hour and 90 days".into()));
        }
        self.project_or_404(project_id)?;
        self.store.set_history_retention(project_id, seconds)?;
        self.project_or_404(project_id)
    }

    fn insert_endpoint(&self, project_id: &str, branch_id: &str, kind: &str) -> Result<Endpoint> {
        let d = &self.config.defaults;
        let ep = Endpoint {
            id: new_id("ep"),
            project_id: project_id.into(),
            branch_id: branch_id.into(),
            kind: kind.into(),
            state: EndpointState::Suspended,
            min_cu: d.min_cu,
            max_cu: d.max_cu,
            cu: d.min_cu,
            suspend_timeout_s: d.suspend_timeout_s,
            host_port: None,
            pooled_port: None,
            last_active: now(),
            created_at: now(),
            data_dir: None,
        };
        self.store.insert_endpoint(&ep)?;
        Ok(ep)
    }

    /// Branch from `parent` (default `main`), either from its current state or — with `at` —
    /// from any point in its history. The parent never stops serving:
    /// - point in history, or parent evicted: restored from object storage
    /// - parent running: `pg_basebackup`
    /// - parent suspended: copy-on-write clone of its data directory
    pub async fn create_branch(
        &self,
        project_id: &str,
        name: &str,
        parent: Option<&str>,
        at: Option<Target>,
    ) -> Result<Branch> {
        self.create_branch_with(project_id, name, parent, at, false).await
    }

    /// [`Control::create_branch`], and with `schema_only` emptied of every row before it exists
    /// ([`DockerDriver::empty_offline`]): nothing ever serves or records the parent's rows.
    pub async fn create_branch_with(
        &self,
        project_id: &str,
        name: &str,
        parent: Option<&str>,
        at: Option<Target>,
        schema_only: bool,
    ) -> Result<Branch> {
        let project = self.project_or_404(project_id)?;
        let name = name.trim();
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_/.".contains(c)) {
            return Err(ControlError::Invalid("branch name: 1-64 of [A-Za-z0-9-_/.]".into()));
        }
        if self.store.branch_by_name(project_id, name)?.is_some() {
            return Err(ControlError::Conflict(format!("branch {name} already exists")));
        }
        let parent = self.branch_in(project_id, parent.unwrap_or("main"))?;
        let parent_ep = self
            .store
            .endpoint_for_branch(&parent.id)?
            .ok_or_else(|| ControlError::NotFound("parent endpoint".into()))?;

        let mut branch = Branch {
            id: new_id("br"),
            project_id: project_id.into(),
            name: name.into(),
            parent_id: Some(parent.id.clone()),
            created_at: now(),
            local_state: LocalState::Local,
            pending_recovery: false,
            parent_at: match at {
                Some(Target::Time(t)) => Some(t),
                _ => None,
            },
            data_dir: None,
            app_password: None,
        };
        // (An emptied branch's tables have none of the parent's rows or sizes.)
        let as_it_is = matches!(at, None | Some(Target::Latest)) && !schema_only;
        if self.driver.engine().is_some() {
            self.fork_branch(&parent, &parent_ep, &branch, at, schema_only).await?;
            self.store.insert_branch(&branch)?;
            self.insert_endpoint(project_id, &branch.id, READ_WRITE)?;
            if as_it_is {
                self.hand_down_schema(&parent.id, &branch.id).await;
            }
            return Ok(branch);
        }
        let dest = self.config.data_path(branch.dir_name());
        {
            let lock = self.lock(&parent_ep.id);
            let _held = lock.lock().await;
            let parent_ep = self.endpoint_or_404(&parent_ep.id)?;
            let parent_local = has_cluster(&self.branch_path(&parent), project.pg_version) && !parent.pending_recovery;
            let result = if at.is_some() || !parent_local {
                self.restore_into(&dest, &project, &parent.id, at.unwrap_or(Target::Latest), None)
                    .await
                    .map(|recover| branch.pending_recovery = recover)
            } else if parent_ep.state == EndpointState::Running {
                self.online_copy(&project, &parent, &parent_ep.id, &dest).await
            } else {
                clone_dir(&self.branch_path(&parent), &dest).await.map_err(Into::into)
            };
            if let Err(e) = result {
                let _ = std::fs::remove_dir_all(&dest);
                return Err(e);
            }
        }
        if schema_only {
            if branch.pending_recovery {
                let _ = std::fs::remove_dir_all(&dest);
                return Err(ControlError::Invalid("a structure-only branch can't be taken from a point in time".into()));
            }
            if let Err(e) = self.driver.docker("A structure-only branch")?.empty_offline(&dest, project.pg_version, &self.config.image(project.pg_version)).await {
                let _ = std::fs::remove_dir_all(&dest);
                return Err(e.into());
            }
        }
        self.store.insert_branch(&branch)?;
        self.insert_endpoint(project_id, &branch.id, READ_WRITE)?;
        if as_it_is {
            self.hand_down_schema(&parent.id, &branch.id).await;
        }
        Ok(branch)
    }

    /// A running parent's data into `dest`: a file-system copy under the backup API (shares
    /// blocks on XFS and btrfs), else `pg_basebackup`.
    pub(crate) async fn online_copy(&self, project: &Project, parent: &Branch, parent_ep: &str, dest: &std::path::Path) -> Result<()> {
        let docker = self.driver.docker("A copy of a running compute")?;
        match docker.online_clone(parent_ep, &project.password, &self.branch_path(parent), dest, project.pg_version).await {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::warn!(error = %e, endpoint = parent_ep, "file-system branch copy failed; using pg_basebackup");
                let _ = std::fs::remove_dir_all(dest);
                let image = self.config.image(project.pg_version);
                docker.basebackup(&project.id, parent_ep, &image, project.pg_version, &project.password, dest).await.map_err(Into::into)
            }
        }
    }

    /// Remove an endpoint's compute and local data.
    async fn teardown_endpoint(&self, ep: &Endpoint) -> Result<()> {
        self.driver.remove(&ep.id).await?;
        self.driver.drop_network(&ep.project_id).await;
        self.store.close_segment(&ep.id)?;
        if !ep.is_primary() {
            let _ = std::fs::remove_dir_all(self.replica_path(ep));
        }
        Ok(())
    }

    pub async fn delete_branch(&self, project_id: &str, branch_id: &str) -> Result<()> {
        let branch = self.branch_in(project_id, branch_id)?;
        if branch.parent_id.is_none() {
            return Err(ControlError::Invalid("the root branch can't be deleted; delete the project".into()));
        }
        self.purge_branch(&branch).await?;
        self.store.delete_branch(&branch.id)?;
        Ok(())
    }

    async fn purge_branch(&self, branch: &Branch) -> Result<()> {
        for ep in self.store.branch_endpoints(&branch.id)? {
            self.teardown_endpoint(&ep).await?;
        }
        self.stop_receiver(&branch.id).await;
        let _ = std::fs::remove_dir_all(self.branch_path(branch));
        let _ = std::fs::remove_dir_all(self.config.spool_dir(&branch.id));
        self.objects.delete_prefix(&pg_storage::objects::branch_prefix(&branch.id)).await?;
        if self.driver.engine().is_some() {
            self.objects.delete_prefix(&prefix(branch.dir_name())).await?;
            self.sizes.lock().unwrap().remove(&branch.id);
        }
        Ok(())
    }

    pub async fn delete_project(&self, project_id: &str) -> Result<()> {
        self.project_or_404(project_id)?;
        for b in self.store.branches(project_id)? {
            self.purge_branch(&b).await?;
        }
        self.store.delete_project(project_id)?;
        self.driver.drop_network(project_id).await;
        self.retire(project_id);
        Ok(())
    }

    // ── relays out ──

    /// A relay for `project_id`'s computes to `to` and nothing else, for `id` (a subscription's
    /// name; one relay each): `to` is an IP literal, checked here as roll checks any address a
    /// tenant chose (`roll_net`: a private one only with `allow_private`, the operator's local
    /// development; this host's own loopback or an unspecified address never, the relay being
    /// elsewhere). The computes have no route out ([`crate::compute`]): this is their only way
    /// to it. Removed with [`Self::close_egress`], with the project's last compute, or by
    /// [`Self::sweep_egress`].
    pub async fn open_egress(&self, project_id: &str, id: &str, to: SocketAddr, allow_private: bool) -> Result<Egress> {
        self.project_or_404(project_id)?;
        if !crate::subscriptions::plain_name(id) {
            return Err(ControlError::Invalid("a relay's id is lowercase letters, digits and _".into()));
        }
        // `::ffff:127.0.0.1` is loopback too.
        let ip = to.ip().to_canonical();
        let to = SocketAddr::new(ip, to.port());
        if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || to.port() == 0 {
            return Err(ControlError::Invalid("a relay out goes to an address and port elsewhere than this host's loopback".into()));
        }
        let url = url::Url::parse(&format!("postgres://{to}/")).map_err(|_| ControlError::Invalid("a relay out goes to an IP address".into()))?;
        if !allow_private && (roll_net::literal_private_host(&url) || roll_net::private_ip(ip)) {
            return Err(ControlError::Invalid("a relay out goes to a public address, not a private one".into()));
        }
        let addr = self.driver.docker("A subscription to another database")?.open_egress(project_id, id, to).await?;
        Ok(Egress { host: crate::compute::egress_name(id), addr })
    }

    /// The relay [`Self::open_egress`] made for `id`, removed (none is fine).
    pub async fn close_egress(&self, id: &str) -> Result<()> {
        match &self.driver {
            Driver::Docker(d) => Ok(d.close_egress(id).await?),
            Driver::Engine(_) => Ok(()),
        }
    }

    /// Every relay of this daemon's whose id `keep` doesn't say is still in use, removed (at
    /// start: what a process that ended left). How many.
    pub async fn sweep_egress(&self, keep: &(dyn Fn(&str) -> bool + Send + Sync)) -> Result<usize> {
        let Driver::Docker(docker) = &self.driver else { return Ok(0) };
        let mut removed = 0;
        for id in docker.egresses().await? {
            if !keep(&id) {
                docker.close_egress(&id).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    // ── read replicas ──

    /// Add a read-only endpoint to a branch: a hot standby that scales (and suspends) on its own,
    /// keeps serving while the primary sleeps, and catches up from object storage.
    pub async fn create_replica(&self, project_id: &str, branch_key: &str) -> Result<Endpoint> {
        let branch = self.branch_in(project_id, branch_key)?;
        self.driver.docker("A read replica")?;
        if self.store.bases(&branch.id)?.is_empty() {
            return Err(ControlError::Conflict(
                "this branch has no history in object storage yet; start its primary once and try again".into(),
            ));
        }
        self.insert_endpoint(project_id, &branch.id, READ_ONLY)
    }

    pub async fn delete_endpoint(&self, endpoint_id: &str) -> Result<()> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        if ep.is_primary() {
            return Err(ControlError::Invalid("a branch's primary endpoint is deleted with the branch".into()));
        }
        let lock = self.lock(endpoint_id);
        let _held = lock.lock().await;
        self.teardown_endpoint(&ep).await?;
        self.store.delete_endpoint(endpoint_id)?;
        Ok(())
    }

    // ── SQL console ──

    /// Run SQL on an endpoint (dashboard SQL editor, MCP). Wakes the compute if needed.
    ///
    /// `read_only`: the SQL runs as a login role made for this one query, reading the app's
    /// tables, views and sequences and nothing more
    /// ([`SqlAs::ReadOnly`]; `default_transaction_read_only` and a statement timeout), dropped
    /// with anything it made when the query ends, even if the caller goes away. The SQL is one
    /// statement, in a read-only transaction roll opened and rolls back ([`read_only`]): Postgres
    /// itself refuses its writes, whatever the SQL does (`SET`, `COMMIT`, an owner's `SECURITY
    /// DEFINER` function), and a second statement is a 400. A standby can't
    /// make the role, and its only user is the superuser: read-only SQL runs on the primary.
    pub async fn query(self: &Arc<Self>, endpoint_id: &str, sql: &str, as_: SqlAs) -> Result<Vec<QueryResult>> {
        Ok(self.query_tagged(endpoint_id, sql, as_, "roll-console").await?.results)
    }

    /// [`Control::query`] whose session shows `app` as its `application_name` (`pg_stat_activity`):
    /// the API names who sent it (`roll tok_…`), so an agent's queries can be told from others'.
    /// `app` is an id roll made (letters, digits, `_`, `-`, spaces).
    ///
    /// Its `notices` are what roll did to the database before the SQL ran: an event trigger, or a
    /// superuser's table's trigger or rule, it disabled because a function it calls wasn't a
    /// superuser's ([`crate::roles::TAKE_BACK`]). They're
    /// logged here too, and follow the error of SQL that fails.
    pub async fn query_tagged(self: &Arc<Self>, endpoint_id: &str, sql: &str, as_: SqlAs, app: &str) -> Result<QueryOutput> {
        self.query_session(endpoint_id, None, sql, as_, app, "main", None).await
    }

    /// [`Control::query_tagged`] within `bound`: at most its rows and bytes kept of the answer
    /// (the rest read and let go: [`QueryOutput::cut`]), and cancelled past its time.
    pub async fn query_bounded(self: &Arc<Self>, endpoint_id: &str, sql: &str, as_: SqlAs, app: &str, bound: Bound) -> Result<QueryOutput> {
        self.query_session(endpoint_id, None, sql, as_, app, "main", Some(bound)).await
    }

    /// `sql` as roll's own ([`SqlAs::Internal`]), after `first` as a batch of its own on the same
    /// session: what `first` sets is in force before `sql` is even parsed. A simple query is
    /// reported whole as it starts (`pg_stat_activity`, which `pg_read_all_stats` reads), `SET`s
    /// and all, and logged before a `SET` in it runs; so a statement that names a secret (a
    /// subscription's connection) goes after `SET track_activities = off` and the logging
    /// settings, never in their batch. `sql`'s results.
    pub async fn query_internal_after(self: &Arc<Self>, endpoint_id: &str, first: &str, sql: &str) -> Result<Vec<QueryResult>> {
        Ok(self.query_session(endpoint_id, Some(first), sql, SqlAs::Internal, "roll-console", "main", None).await?.results)
    }

    /// `sql` as roll's own ([`SqlAs::Internal`]) in database `db` of the endpoint's cluster
    /// rather than `main` (the pooler's lookup is in `postgres`, whose owner is the superuser).
    pub async fn query_internal_in(self: &Arc<Self>, endpoint_id: &str, db: &str, sql: &str) -> Result<Vec<QueryResult>> {
        Ok(self.query_session(endpoint_id, None, sql, SqlAs::Internal, "roll-console", db, None).await?.results)
    }

    #[allow(clippy::too_many_arguments)]
    async fn query_session(self: &Arc<Self>, endpoint_id: &str, first: Option<&str>, sql: &str, as_: SqlAs, app: &str, db: &str, bound: Option<Bound>) -> Result<QueryOutput> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        let project = self.project_or_404(&ep.project_id)?;
        if !self.runs(&project.id) {
            let q = crate::cluster::Sql { endpoint: ep.id, first: first.map(Into::into), sql: sql.into(), as_, app: app.into(), db: db.into(), bound };
            return self.query_on_owner(&project.id, q).await;
        }
        self.query_here(endpoint_id, first, sql, as_, app, db, bound).await
    }

    /// [`Control::query_session`] on this node, which has the project or takes it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn query_here(self: &Arc<Self>, endpoint_id: &str, first: Option<&str>, sql: &str, as_: SqlAs, app: &str, db: &str, bound: Option<Bound>) -> Result<QueryOutput> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        let project = self.project_or_404(&ep.project_id)?;
        let addr = self.ensure_running(endpoint_id).await?;
        self.connection_opened(endpoint_id);
        // Detached: the role made for a read-only query is dropped even if this request isn't
        // awaited to the end.
        let app: String = app.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' ')).take(63).collect();
        let login = match as_ {
            SqlAs::App | SqlAs::AppOwner => {
                let mut branch = self.store.branch(&ep.branch_id)?.ok_or_else(|| ControlError::NotFound(format!("branch {}", ep.branch_id)))?;
                if as_ == SqlAs::AppOwner && branch.app_password.is_none() {
                    // Boxed: making the role runs roll's own SQL through here.
                    branch = Box::pin(self.ensure_app_role(&ep.project_id, &branch.id)).await?;
                }
                let password = branch.app_password.ok_or_else(|| ControlError::Conflict(format!("branch {} has no role of its own yet", branch.id)))?;
                Some((branch.id, password))
            }
            _ => None,
        };
        let ran_as = login.as_ref().map(|(role, _)| role.clone());
        let (sql, first, password, pg_version, db) = (sql.to_string(), first.map(str::to_string), project.password.clone(), project.pg_version, db.to_string());
        let out = tokio::spawn(async move {
            let mut notices = Vec::new();
            let out = match login {
                Some((role, password)) => run_as_app(addr, &role, &password, &sql, &app, as_ == SqlAs::App, bound).await,
                None => run_sql(addr, &password, pg_version, Run { first: first.as_deref(), sql: &sql, as_, app: &app, db: &db, bound }, &mut notices).await,
            };
            (notices, out)
        })
        .await;
        self.connection_closed(endpoint_id);
        let (notices, out) = out.map_err(|e| ControlError::Internal(anyhow::anyhow!("the query task failed: {e}")))?;
        for notice in &notices {
            warn!(endpoint = endpoint_id, project = %project.id, "{notice}");
        }
        let (messages, cut) = match out {
            Err(ControlError::Invalid(e)) if !notices.is_empty() => return Err(ControlError::Invalid(format!("{e}\nBefore it ran: {}", notices.join("\n")))),
            // What only a superuser may do: say why it isn't one, and what roll does instead.
            Err(ControlError::Invalid(e)) if as_ == SqlAs::AppOwner && e.starts_with("42501:") => {
                return Err(ControlError::Invalid(format!(
                    "{e}\nHere SQL runs as the branch's own role ({}), never the project's superuser: it owns the database and makes tables, \
                     migrations and trusted extensions, but not roles, other extensions (roll makes {}: POST /v1/endpoints/{endpoint_id}/extensions), \
                     COPY … PROGRAM, the server's files or ALTER SYSTEM.",
                    ran_as.as_deref().unwrap_or_default(),
                    crate::roles::ROLL_MADE_EXTENSIONS.join(", "),
                )));
            }
            out => out?,
        };

        let mut results = Vec::new();
        let mut current = QueryResult::default();
        for m in messages {
            match m {
                tokio_postgres::SimpleQueryMessage::RowDescription(cols) => {
                    current.columns = cols.iter().map(|c| c.name().to_string()).collect();
                }
                tokio_postgres::SimpleQueryMessage::Row(row) => {
                    if current.columns.is_empty() {
                        current.columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    current.rows.push((0..row.len()).map(|i| row.get(i).map(str::to_string)).collect());
                }
                tokio_postgres::SimpleQueryMessage::CommandComplete(n) => {
                    current.affected = n;
                    results.push(std::mem::take(&mut current));
                }
                _ => {}
            }
        }
        Ok(QueryOutput { results, notices, ran_as: if as_ == SqlAs::AppOwner { ran_as } else { None }, cut })
    }

    /// Make one of [`crate::roles::ROLL_MADE_EXTENSIONS`] on an endpoint's database, as roll's own
    /// SQL ([`SqlAs::Internal`]): extensions that need a superuser to make, which roll vetted for
    /// a database whose owner is a role handed to code. Whether it was made now (`false`: it was
    /// there already). Any other is refused: a trusted one the database's owner makes itself.
    pub async fn create_extension(self: &Arc<Self>, endpoint_id: &str, name: &str) -> Result<bool> {
        if !crate::roles::ROLL_MADE_EXTENSIONS.contains(&name) {
            return Err(ControlError::Invalid(format!(
                "roll makes only these extensions: {}. A trusted one (pgcrypto, citext, pg_trgm, …) the database's owner makes itself with CREATE EXTENSION",
                crate::roles::ROLL_MADE_EXTENSIONS.join(", ")
            )));
        }
        let ep = self.endpoint_or_404(endpoint_id)?;
        if !ep.is_primary() {
            return Err(ControlError::Invalid("extensions are made on a branch's primary endpoint; its replicas follow".into()));
        }
        let sql = format!(
            "{}SELECT NOT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = '{name}'); {}",
            crate::roles::NO_TRIGGERS,
            crate::roles::extension_sql(name)
        );
        let r = self.query(&ep.id, &sql, SqlAs::Internal).await?;
        Ok(r.iter().rev().find_map(|r| r.rows.first()?.first().cloned().flatten()).is_some_and(|v| v == "t"))
    }

    /// The 20 slowest statements by mean time that the database's own roles ran ([`ours`]: its
    /// owners, roles that are members of one or of `roll_reader`, roll's query roles) and roles
    /// dropped since ("a dropped role's query": roll drops its query roles after each query, but
    /// a dropped role's name isn't known any more). Read from
    /// `pg_stat_statements` as roll's own SQL, since its text is shown only to the role that ran a
    /// statement or to `pg_read_all_stats`, which no query role holds; never the superuser's or
    /// any other role's, and never one that holds a password ([`shown`]). The extension's own
    /// view, found through `pg_extension` (its schema may be the app's, which can't replace an
    /// extension's member). A conflict when the database hasn't made it (`POST …/extensions`).
    pub async fn slow_queries(self: &Arc<Self>, endpoint_id: &str) -> Result<QueryResult> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        let find = format!(
            "{}SELECT x.nspname FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace x ON x.oid = e.extnamespace WHERE e.extname = 'pg_stat_statements'",
            crate::roles::NO_TRIGGERS
        );
        let found = self.query(&ep.id, &find, SqlAs::Internal).await?;
        let Some(schema) = found.iter().rev().find_map(|r| r.rows.first()?.first().cloned().flatten()) else {
            return Err(ControlError::Conflict(
                "pg_stat_statements isn't made in this database: make it once (POST /v1/endpoints/{id}/extensions {\"name\": \"pg_stat_statements\"}, the postgres_create_extension tool)".into(),
            ));
        };
        let schema = format!("\"{}\"", schema.replace('"', "\"\""));
        let sql = format!(
            "{}SELECT {} AS query, coalesce(u.rolname::text, 'a dropped role''s query') AS role, \
             s.calls, pg_catalog.round(s.mean_exec_time::numeric, 2) AS mean_ms, pg_catalog.round(s.total_exec_time::numeric, 2) AS total_ms, s.rows, \
             pg_catalog.round((100.0 * s.shared_blks_hit / nullif(s.shared_blks_hit + s.shared_blks_read, 0))::numeric, 1) AS cache_hit_pct \
             FROM {schema}.pg_stat_statements s LEFT JOIN pg_catalog.pg_roles u ON u.oid = s.userid \
             WHERE s.dbid = (SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database()) AND s.query NOT LIKE '%pg_stat_statements%' \
               AND (u.oid IS NULL OR {}) \
             ORDER BY s.mean_exec_time DESC LIMIT 20",
            crate::roles::NO_TRIGGERS,
            shown("s.query", 500),
            ours("u"),
        );
        let mut out = self.query(&ep.id, &sql, SqlAs::Internal).await?;
        Ok(out.pop().unwrap_or_default())
    }

    /// The database's client sessions now, blocked ones first (`sessions`), and its health
    /// checks (`checks`), read as roll's own SQL: `pg_stat_activity` shows another role's
    /// session to no query role (none holds `pg_read_all_stats`), so read-only SQL would see
    /// every transaction but its own as none. Every session is there, with who, its state,
    /// waits, blockers and times; where it connects from, its application name and its
    /// statement's text only for the database's own roles ([`ours`]), never a statement that
    /// could hold a password ([`shown`]): another role's (the superuser's) says so.
    pub async fn activity(self: &Arc<Self>, endpoint_id: &str) -> Result<(QueryResult, QueryResult)> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        let sql = format!(
            r#"{}SELECT a.pid, a.usename AS "user", CASE WHEN o.ours THEN a.application_name END AS app, CASE WHEN o.ours THEN a.client_addr::text END AS client, a.state,
  a.wait_event_type || coalesce(':' || a.wait_event, '') AS waiting_on, pg_catalog.pg_blocking_pids(a.pid) AS blocked_by,
  pg_catalog.round(EXTRACT(epoch FROM pg_catalog.now() - a.xact_start)::numeric, 1) AS transaction_s,
  pg_catalog.round(EXTRACT(epoch FROM pg_catalog.now() - a.query_start)::numeric, 1) AS query_s,
  CASE WHEN o.ours THEN {} ELSE '[not shown: another role''s statement]' END AS query
FROM pg_catalog.pg_stat_activity a LEFT JOIN pg_catalog.pg_roles u ON u.oid = a.usesysid CROSS JOIN LATERAL (SELECT {} AS ours) o
WHERE a.datname = pg_catalog.current_database() AND a.pid <> pg_catalog.pg_backend_pid() AND a.backend_type = 'client backend'
ORDER BY pg_catalog.cardinality(pg_catalog.pg_blocking_pids(a.pid)) DESC, a.xact_start NULLS LAST; {HEALTH_SQL}"#,
            crate::roles::NO_TRIGGERS,
            shown("a.query", 300),
            ours("u"),
        );
        let mut out = self.query(&ep.id, &sql, SqlAs::Internal).await?;
        let checks = out.pop().unwrap_or_default();
        Ok((out.pop().unwrap_or_default(), checks))
    }

    // ── decoy roles ──

    /// Make `role` a decoy of the project (roll secrets' Postgres decoys): from here on the proxy
    /// refuses its logins on every endpoint of the project, as Postgres refuses a wrong password,
    /// without waking a compute, and tells [`Control::on_decoy_login`]'s listeners. It's also
    /// made `NOLOGIN` (with no password) on the root branch, for any way in around the proxy.
    /// The name is the caller's, so it looks like the roles it makes; one that exists is refused,
    /// and so is any on an image whose answers the decoy can't match.
    pub async fn create_decoy_role(self: &Arc<Self>, project_id: &str, role: &str) -> Result<DecoyRole> {
        let pg_version = self.project_or_404(project_id)?.pg_version;
        if !decoy_name_ok(role) {
            return Err(ControlError::Invalid("a decoy role's name is 1-62 of [a-z0-9_], not starting with a digit or pg_".into()));
        }
        if self.store.is_decoy_role(project_id, role)? {
            return Err(ControlError::Conflict(format!("{role} is a decoy already")));
        }
        if self.driver.engine().is_some() {
            return Err(ControlError::Invalid("decoy roles aren't available on roll's engine yet".into()));
        }
        let ep = self.root_endpoint(project_id)?;
        // Its compute is up for the role anyway: what its image answers is known before any login.
        let port = self.ensure_running(&ep.id).await?.port();
        if self.answers(&self.image(pg_version), pg_version, Some((&ep.id, port))).await.is_none() {
            return Err(ControlError::Invalid("roll can't answer a decoy role's logins as this database's Postgres image does, so one here could be told from a missing role".into()));
        }
        // First in Postgres: this fails for a role that exists, which must never become a decoy.
        self.query(&ep.id, &format!("CREATE ROLE {role} NOLOGIN"), SqlAs::Internal).await?;
        let mut salt = [0u8; 16];
        roll_crypto::random(&mut salt);
        use base64::Engine as _;
        if let Err(e) = self.store.insert_decoy_role(project_id, role, &base64::engine::general_purpose::STANDARD.encode(salt)) {
            let _ = self.query(&ep.id, &format!("DROP ROLE IF EXISTS {role}"), SqlAs::Internal).await;
            return Err(e.into());
        }
        Ok(DecoyRole { role: role.to_string(), endpoint_id: ep.id })
    }

    /// Drop a decoy role: from Postgres (with anything granted to it), then from the proxy's
    /// table. Done already (or never a decoy) is fine.
    pub async fn drop_decoy_role(self: &Arc<Self>, project_id: &str, role: &str) -> Result<()> {
        self.project_or_404(project_id)?;
        if !self.store.is_decoy_role(project_id, role)? {
            return Ok(());
        }
        // Only names `create_decoy_role` took are in the table.
        let ep = self.root_endpoint(project_id)?;
        let sql = format!("DO $$ BEGIN IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{role}') THEN EXECUTE 'DROP OWNED BY {role}'; EXECUTE 'DROP ROLE {role}'; END IF; END $$;");
        self.query(&ep.id, &sql, SqlAs::Internal).await?;
        self.store.delete_decoy_role(project_id, role)?;
        Ok(())
    }

    /// Hear of every decoy role's login this node's proxy refuses (called on the login's task:
    /// hand anything slow off).
    pub fn on_decoy_login(&self, f: impl Fn(&DecoyLogin) + Send + Sync + 'static) {
        self.decoy_listeners.lock().unwrap().push(Arc::new(f));
    }

    fn tell_decoy_login(&self, login: &DecoyLogin) {
        let listeners = self.decoy_listeners.lock().unwrap().clone();
        for f in listeners {
            f(login);
        }
    }

    // ── what computes answer before a password (decoy roles) ──

    /// What `image` answers before a password is checked, learned first when it isn't known:
    /// from the endpoint's compute when it's up (`running`: its id and host port), else from a
    /// compute started for that alone (a decoy's login never wakes an endpoint). `None`: the
    /// decoy can't answer as it does (or it couldn't be asked).
    async fn answers(&self, image: &str, pg_version: u32, running: Option<(&str, u16)>) -> Option<Arc<Answers>> {
        if let Some(answers) = self.cached(image) {
            return answers;
        }
        let _held = self.learning_lock(image).lock_owned().await;
        if let Some(answers) = self.cached(image) {
            return answers;
        }
        let learned = match running {
            Some((endpoint, port)) => match self.driver.image_id(endpoint).await {
                Ok(id) => self.learn_at(image, &id, pg_version, port).await,
                Err(e) => Err(e),
            },
            None => self.learn_alone(image, pg_version).await,
        };
        learned.unwrap_or_else(|e| {
            warn!(image, error = %e, "learning what a compute image answers failed");
            None
        })
    }

    /// `image`'s answers if they're learned (from this process's copy, else the catalog's).
    fn cached(&self, image: &str) -> Option<Option<Arc<Answers>>> {
        if let Some(k) = self.known.lock().unwrap().get(image) {
            return Some(k.answers.clone());
        }
        let row = self.store.compute_answers_of(image).ok()??;
        let answers = match row.answers.map(|j| serde_json::from_str::<Answers>(&j)) {
            Some(Ok(answers)) if answers.complete() => Some(Arc::new(answers)),
            // A row this version can't read is learned again.
            Some(_) => {
                let _ = self.store.delete_compute_answers_of(image);
                return None;
            }
            None => None,
        };
        self.known.lock().unwrap().insert(image.into(), Known { image_id: row.image_id, answers: answers.clone() });
        Some(answers)
    }

    fn learning_lock(&self, image: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.learning.lock().unwrap().entry(image.to_string()).or_default().clone()
    }

    /// Learn `image` from a compute of its own unless it's learned already, retrying with a
    /// backoff: at start, so a decoy's login never waits for it. One node at a time claims it in
    /// the catalog; another's claim means waiting for its result.
    async fn learn_ahead(self: Arc<Self>, image: String, pg_version: u32) {
        let mut wait = Duration::from_secs(5);
        loop {
            {
                let _held = self.learning_lock(&image).lock_owned().await;
                if self.cached(&image).is_some() {
                    return;
                }
                match self.store.claim_compute_answers(&image, &self.holder, CLAIM_S) {
                    Ok(true) => {
                        let started = std::time::Instant::now();
                        let learned = self.learn_alone(&image, pg_version).await;
                        let _ = self.store.release_compute_answers_claim(&image, &self.holder);
                        match learned {
                            Ok(_) => return info!(image, ms = started.elapsed().as_millis() as u64, "learned a compute image ahead of any login"),
                            Err(e) => warn!(image, error = %e, retry_s = wait.as_secs(), "learning what a compute image answers failed"),
                        }
                    }
                    Ok(false) => {}
                    Err(e) => warn!(image, error = %e, "claiming a compute image to learn failed"),
                }
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(600));
        }
    }

    /// Forget every image's answers: each is learned again when it's next needed (as after an
    /// upgrade that moves the pinned images).
    pub fn forget_compute_answers(&self) -> anyhow::Result<()> {
        self.store.delete_compute_answers()?;
        self.known.lock().unwrap().clear();
        Ok(())
    }

    /// After `endpoint`'s compute started on `image`: learn what it answers, unless that's known
    /// for the image it runs (a reference by digest can't move; a tag can).
    async fn check_answers(self: Arc<Self>, endpoint: String, image: String, pg_version: u32, port: u16) {
        // (No decoy roles on roll's engine yet.)
        if self.driver.engine().is_some() || (image.contains("@sha256:") && self.cached(&image).is_some()) {
            return;
        }
        let _held = self.learning_lock(&image).lock_owned().await;
        let learned = async {
            let id = self.driver.image_id(&endpoint).await?;
            if self.cached(&image).is_some() && self.known.lock().unwrap().get(&image).is_some_and(|k| k.image_id == id) {
                return Ok(None);
            }
            self.learn_at(&image, &id, pg_version, port).await
        };
        if let Err(e) = learned.await {
            warn!(endpoint, image, error = %e, "learning what a compute image answers failed");
        }
    }

    /// Ask the compute at `port` (running `image`, whose id is `image_id`) and keep its answers.
    async fn learn_at(&self, image: &str, image_id: &str, pg_version: u32, port: u16) -> anyhow::Result<Option<Arc<Answers>>> {
        let answers = pg_proxy::decoy::learn::learn(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?;
        let json = answers.as_ref().map(serde_json::to_string).transpose()?;
        self.store.put_compute_answers(&ComputeAnswers { image: image.into(), image_id: image_id.into(), answers: json }, pg_version)?;
        match answers {
            Some(_) => info!(image, "learned what a compute image answers before a password"),
            None => warn!(image, "a decoy can't answer as this compute image does: decoy roles' logins on it go to Postgres"),
        }
        let answers = answers.map(Arc::new);
        self.known.lock().unwrap().insert(image.into(), Known { image_id: image_id.into(), answers: answers.clone() });
        Ok(answers)
    }

    /// Learn `image`'s answers from a compute of an empty cluster, started for that alone.
    async fn learn_alone(&self, image: &str, pg_version: u32) -> anyhow::Result<Option<Arc<Answers>>> {
        let id = new_id("learn");
        let dir = self.config.home.join("learn").join(&id);
        let password = new_password();
        // A network of its own, gone with it.
        let spec = RunSpec { endpoint_id: &id, project_id: &id, image: image.into(), pg_version, data_dir: &dir, password: &password, cpus: 0.5, mem_mb: 256, shared_buffers_mb: 32, cache_mb: 64, pooler: None };
        let learned = async {
            let port = self.driver.docker("Learning from a compute of its own")?.run(&spec, READY_TIMEOUT).await?.direct;
            let image_id = self.driver.image_id(&id).await?;
            self.learn_at(image, &image_id, pg_version, port).await
        }
        .await;
        let _ = self.driver.remove(&id).await;
        self.driver.drop_network(&id).await;
        let _ = std::fs::remove_dir_all(&dir);
        learned
    }

    /// The primary endpoint of the project's root branch.
    fn root_endpoint(&self, project_id: &str) -> Result<Endpoint> {
        let root = self.store.branches(project_id)?.into_iter().find(|b| b.parent_id.is_none()).ok_or_else(|| ControlError::NotFound("root branch".into()))?;
        self.store.endpoint_for_branch(&root.id)?.ok_or_else(|| ControlError::NotFound("primary endpoint".into()))
    }

    /// The address of `endpoint`'s pooler ([`Path::Pooled`]), its compute started if it sleeps,
    /// once the lookup its logins call is there ([`Control::ensure_pooler_login`]). `None`: its
    /// compute runs no pooler (an image without one, or the pooled URL is off).
    pub async fn wake_pooled(self: &Arc<Self>, endpoint_id: &str) -> Result<Option<SocketAddr>> {
        if self.config.pooler.is_none() {
            return Ok(None);
        }
        // An image with no pooler isn't woken just to say so. A running compute's own port says.
        let ep = self.endpoint_or_404(endpoint_id)?;
        if ep.state != EndpointState::Running {
            let image = self.config.image(self.project_or_404(&ep.project_id)?.pg_version);
            let cached = self.image_pools.lock().unwrap().get(&image).copied();
            let pools = match cached {
                Some(p) => Some(p),
                None => {
                    let p = self.driver.image_pools(&image).await;
                    if let Some(p) = p.filter(|_| image.contains("@sha256:")) {
                        self.image_pools.lock().unwrap().insert(image.clone(), p);
                    }
                    p
                }
            };
            if pools == Some(false) {
                return Ok(None);
            }
        }
        self.ensure_running(endpoint_id).await?;
        let ep = self.endpoint_or_404(endpoint_id)?;
        if ep.state != EndpointState::Running {
            return Err(ControlError::Conflict(format!("endpoint {endpoint_id} was suspended meanwhile; connect again")));
        }
        let Some(port) = ep.pooled_port else { return Ok(None) };
        self.ensure_pooler_login(&ep).await?;
        Ok(Some(SocketAddr::from((Ipv4Addr::LOCALHOST, port))))
    }

    /// The pooler's login lookup ([`crate::roles::POOLER_SQL`]) on `ep`'s running compute: made
    /// on a primary, as roll's own SQL in the `postgres` database, once each start; a replica gets
    /// it from its primary (made there first if it isn't), through replication.
    async fn ensure_pooler_login(self: &Arc<Self>, ep: &Endpoint) -> Result<()> {
        if self.pooler_ready.lock().unwrap().contains(&ep.id) {
            return Ok(());
        }
        // One at a time: two first logins at once would both make the roles.
        let lock = self.lock(&format!("pooler-login:{}", ep.id));
        let _held = lock.lock().await;
        if self.pooler_ready.lock().unwrap().contains(&ep.id) {
            return Ok(());
        }
        if ep.is_primary() {
            self.query_internal_in(&ep.id, "postgres", crate::roles::POOLER_SQL).await?;
        } else {
            const THERE: &str = "SELECT to_regprocedure('roll_pooler.lookup(text)') IS NOT NULL";
            let there = |r: Vec<QueryResult>| r.last().and_then(|r| r.rows.first()).and_then(|r| r.first().cloned().flatten()).is_some_and(|v| v == "t");
            if !there(self.query_internal_in(&ep.id, "postgres", THERE).await?) {
                let primary = self.store.endpoint_for_branch(&ep.branch_id)?.ok_or_else(|| ControlError::NotFound("primary endpoint".into()))?;
                Box::pin(self.ensure_pooler_login(&primary)).await?;
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                while !there(self.query_internal_in(&ep.id, "postgres", THERE).await?) {
                    if std::time::Instant::now() > deadline {
                        return Err(ControlError::Internal(anyhow::anyhow!("the replica {} hasn't replayed its primary's pooler login lookup", ep.id)));
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
        self.pooler_ready.lock().unwrap().insert(ep.id.clone());
        Ok(())
    }

    /// A pooled client's traffic: the endpoint's last activity moves (at most once every
    /// [`pg_proxy::TOUCH_EVERY`] for the endpoint), but it isn't a connection that keeps the
    /// compute awake.
    pub(crate) fn touch(&self, endpoint: &str) {
        let now = std::time::Instant::now();
        let mut touched = self.touched.lock().unwrap();
        if touched.get(endpoint).is_some_and(|t| now.duration_since(*t) < pg_proxy::TOUCH_EVERY) {
            return;
        }
        touched.insert(endpoint.to_string(), now);
        drop(touched);
        let _ = self.store.touch_endpoint(endpoint);
    }

    pub(crate) fn connection_opened(&self, endpoint: &str) {
        *self.connections.lock().unwrap().entry(endpoint.to_string()).or_default() += 1;
        let _ = self.store.touch_endpoint(endpoint);
    }

    pub(crate) fn connection_closed(&self, endpoint: &str) {
        if let Some(n) = self.connections.lock().unwrap().get_mut(endpoint) {
            *n = n.saturating_sub(1);
        }
        let _ = self.store.touch_endpoint(endpoint);
    }
}

/// A name `CREATE ROLE` takes unquoted, that Postgres won't cut (63 bytes) and doesn't reserve.
fn decoy_name_ok(role: &str) -> bool {
    (1..=62).contains(&role.len())
        && role.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !role.as_bytes()[0].is_ascii_digit()
        && !role.starts_with("pg_")
}

/// One query's messages: as the owner, or (`read_only`) as a role made for it and dropped after.
/// Who SQL on an endpoint runs as ([`Control::query`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SqlAs {
    /// A role made for the query whose one membership is `roll_reader` ([`crate::roles::READER_SQL`]:
    /// `USAGE` on the app's schemas, `SELECT` on what the database's owners own there), running
    /// one statement in a read-only transaction that's rolled back ([`read_only`]): Postgres
    /// refuses its writes. It holds no owner's rights, so row-level security filters what it
    /// reads and it can't cancel or end the app's sessions, and no predefined role: no
    /// `pg_read_all_data` (a subscription's `subconninfo`, user mappings' options, `pg_authid`'s
    /// verifiers) and no `pg_read_all_stats` (other roles' statements). A function an owner wrote
    /// that the SQL calls (by name, or one that shadows the catalog's by a closer argument type,
    /// whatever the path) runs with these rights and no more. A read moves no owner and takes no
    /// lock of the app's: a table the superuser still owns isn't readable until the next write
    /// gives it to `roll_owner` (docs/permissions.md).
    ReadOnly,
    /// A role made for the query that is a member of the roles owning the app's objects (the
    /// database's `roll_owner`, which takes what the superuser owns there first, waiting a second
    /// at most for each object's lock, and a branch's app role: `roles::OWNERS_SQL`) and of
    /// nothing else, checked: never a predefined role, never more than an owner's rights. Rows
    /// and schema changes, never the superuser's powers (roles, `COPY … PROGRAM`, the server's
    /// files). What it makes stays, owned by `roll_owner`, and `roll_reader` reads it. Without
    /// `may_drop` it's a member of `roll_no_drop` too, and Postgres refuses its drops of tables,
    /// columns, schemas and the like (deleting rows is a write).
    Writer { may_drop: bool },
    /// The project's superuser, for the operator's SQL and a grant's that may `admin` the
    /// endpoint. It's their SQL, so it runs under the database's own settings, which the
    /// database's owner (a branch's app role, a writer) can set: under its `search_path` an
    /// unqualified name may resolve to that role's function and run as the superuser, and a
    /// `role` would make the session that role (docs/permissions.md). A session of roll's own
    /// resets those settings before it ([`crate::roles::TAKE_BACK`]).
    Owner,
    /// The project's superuser for roll's own work (app roles, decoys, rolld's link SQL): it runs
    /// as the superuser (checked), only the catalog's names resolve, row-level security never
    /// filters, and from Postgres 17 no event trigger fires ([`crate::roles::catalog_only`],
    /// [`crate::roles::NO_TRIGGERS`]), whatever the database's owner set.
    Internal,
    /// The endpoint's branch's own role (`app_connection_uri`'s), logged in with its password on
    /// the compute, with only the catalog's names in its path to start with: what the branch's
    /// code runs as, so whatever the SQL reaches (a view, a function, a trigger the code made)
    /// runs with that role's rights and nothing more. No session of the superuser's is opened. A
    /// branch with no role yet is a conflict.
    App,
    /// The operator's and `admin` grants' SQL where tenants never hold the superuser (roll's
    /// hosted fleet, [`crate::Config::tenant_superuser`] off): signed in as the endpoint's
    /// branch's own role, made first if the branch has none. It owns the database and the app's
    /// objects (tables, migrations, trusted extensions) but isn't a superuser and holds none of
    /// the roles that run programs or read the server's files, so nothing the SQL does (`RESET
    /// ROLE`, `SET SESSION AUTHORIZATION`, a `DO` block) reaches more. Unlike [`SqlAs::App`] it
    /// keeps the database's `search_path`: it's the role's own session, so whatever an
    /// unqualified name finds runs with that role's rights, as the app's code would.
    AppOwner,
}

/// Drives a session of roll's own and keeps what its take-back said it did: the warnings that
/// carry [`crate::roles::TOOK_BACK`]. Only for a session that runs nothing but roll's SQL (someone
/// else's could raise the same).
async fn told(mut connection: tokio_postgres::Connection<tokio_postgres::Socket, tokio_postgres::tls::NoTlsStream>) -> Vec<String> {
    let mut said = Vec::new();
    while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
        if let tokio_postgres::AsyncMessage::Notice(notice) = message
            && notice.code().code() == crate::roles::TOOK_BACK
        {
            said.push(notice.message().to_string());
        }
    }
    said
}

/// Ends a session. What its take-back said goes to `notices`: `None` for a session whose
/// take-back failed (nothing it said was kept; the next one does it again) or whose SQL wasn't
/// roll's.
async fn close(client: tokio_postgres::Client, connection: JoinHandle<Vec<String>>, notices: Option<&mut Vec<String>>) {
    drop(client);
    let said = connection.await.unwrap_or_default();
    if let Some(notices) = notices {
        notices.extend(said);
    }
}

/// `sql` as the branch's own role ([`SqlAs::App`], [`SqlAs::AppOwner`]): its login, on the
/// compute; `pinned`, starting with only the catalog's names in its path (a role that isn't a
/// superuser can't turn event triggers off; those it fires run as itself).
async fn run_as_app(addr: SocketAddr, role: &str, password: &str, sql: &str, app: &str, pinned: bool, bound: Option<Bound>) -> Result<(Vec<tokio_postgres::SimpleQueryMessage>, bool)> {
    let mut config = tokio_postgres::Config::new();
    config
        .host(addr.ip().to_string())
        .port(addr.port())
        .user(role)
        .password(password)
        .dbname("main")
        .application_name(app)
        .connect_timeout(std::time::Duration::from_secs(10));
    if pinned {
        config.options("-c search_path=pg_catalog,pg_temp");
    }
    let (client, connection) = config.connect(tokio_postgres::NoTls).await.map_err(|e| ControlError::Internal(anyhow::anyhow!("signing in as the branch's role: {}", pg_error_text(&e))))?;
    let connection = tokio::spawn(connection);
    let messages = simple(&client, sql, bound).await;
    drop(client);
    let _ = connection.await;
    messages
}

/// How much of an answer [`Control::query_bounded`] keeps, and for how long its SQL may run.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bound {
    /// Rows kept, across its statements.
    pub rows: usize,
    /// Bytes of their cells kept, each counted as JSON holds it ([`cell_bytes`]).
    pub bytes: usize,
    /// Past this, the SQL is cancelled (Postgres's cancel request: a `SET statement_timeout` in
    /// it doesn't outlast it) and it fails.
    pub ms: u64,
}

/// What a cell of an answer counts against a [`Bound`]'s bytes: [`CELL_BYTES`], plus its text as
/// JSON escapes it (a quote or a backslash two bytes, another control character up to six). A
/// null or an empty cell isn't free, so a wide answer of them is bounded too (apps' review 31,
/// finding 7): every cell is held, then written, then read again by whoever asked.
fn cell_bytes(cell: Option<&str>) -> usize {
    CELL_BYTES
        + cell.map_or(0, |s| {
            s.bytes().map(|b| match b {
                b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
                b if b < 0x20 => 6,
                _ => 1,
            }).sum()
        })
}

/// What every cell of an answer costs against a [`Bound`] before its text ([`cell_bytes`]).
pub const CELL_BYTES: usize = 8;

/// `sql` as a simple query on `client`: every message, or within `bound` the rows that fit it.
/// Rows past it are read and let go, so its statements finish as sent (a write isn't undone
/// because its answer was long) and nothing past it is held. Whether any were let go.
async fn simple(client: &tokio_postgres::Client, sql: &str, bound: Option<Bound>) -> Result<(Vec<tokio_postgres::SimpleQueryMessage>, bool)> {
    use futures::StreamExt;
    use tokio_postgres::SimpleQueryMessage;
    let Some(b) = bound else {
        return client.simple_query(sql).await.map(|m| (m, false)).map_err(|e| ControlError::Invalid(pg_error_text(&e)));
    };
    let stream = client.simple_query_raw(sql).await.map_err(|e| ControlError::Invalid(pg_error_text(&e)))?;
    let deadline = tokio::time::sleep(std::time::Duration::from_millis(b.ms));
    tokio::pin!(stream, deadline);
    let (mut out, mut rows, mut bytes, mut cut, mut late) = (Vec::new(), 0usize, 0usize, false, false);
    loop {
        tokio::select! {
            m = stream.next() => match m {
                None => break,
                Some(Err(_)) if late => return Err(ControlError::Invalid(format!("57014: it ran past {} ms, so it was cancelled", b.ms))),
                Some(Err(e)) => return Err(ControlError::Invalid(pg_error_text(&e))),
                Some(Ok(SimpleQueryMessage::Row(r))) => {
                    let size: usize = (0..r.len()).map(|i| cell_bytes(r.get(i))).sum();
                    if rows < b.rows && bytes + size <= b.bytes {
                        rows += 1;
                        bytes += size;
                        out.push(SimpleQueryMessage::Row(r));
                    } else {
                        cut = true;
                    }
                }
                Some(Ok(m)) => out.push(m),
            },
            () = &mut deadline, if !late => {
                late = true;
                let _ = client.cancel_token().cancel_query(tokio_postgres::NoTls).await;
            }
        }
    }
    Ok((out, cut))
}

/// `sql` as [`SqlAs::ReadOnly`] runs it on `reader`, a session of this one call's role (dropped
/// after, so nothing the SQL `SET`s reaches another call): one statement, in a transaction that's
/// read-only before anything of the caller's runs, rolled back after.
///
/// - roll's own first query takes the transaction's snapshot: Postgres lets `SET TRANSACTION READ
///   WRITE` (or `BEGIN READ WRITE`, `SET transaction_read_only`) make a transaction read-write
///   only before that, so a function the database's owner made `SECURITY DEFINER` runs read-only too.
/// - Postgres parses `sql` as a prepared statement first (the extended protocol's Parse, which
///   refuses a second statement), so a `COMMIT` in it can't be followed by a transaction of its
///   own. roll never splits or parses it. The same text then runs as a simple query, with nothing
///   between, so its answer is text as every other mode's is.
/// - Always rolled back: Postgres sends a `NOTIFY` from a read-only transaction that commits.
async fn read_only(reader: &tokio_postgres::Client, sql: &str, bound: Option<Bound>) -> Result<(Vec<tokio_postgres::SimpleQueryMessage>, bool)> {
    if let Err(e) = reader.batch_execute("BEGIN TRANSACTION READ ONLY; SELECT 1").await {
        return Err(ControlError::Internal(anyhow::anyhow!("opening a read-only transaction: {}", pg_error_text(&e))));
    }
    let out = match reader.prepare(sql).await {
        Err(e) if e.as_db_error().is_some_and(|d| d.message() == "cannot insert multiple commands into a prepared statement") => {
            Err(ControlError::Invalid("read-only SQL runs one statement at a time: send each statement in a call of its own".into()))
        }
        Err(e) => Err(ControlError::Invalid(pg_error_text(&e))),
        Ok(_) => simple(reader, sql, bound).await,
    };
    let _ = reader.batch_execute("ROLLBACK").await;
    out
}

/// What [`run_sql`] runs: `sql`, as `as_`, shown as `app`. `first`: a batch run on the same
/// session before it ([`Control::query_internal_after`]); only roll's own SQL has one. `db`: the
/// database, `main` but for roll's own SQL in another ([`Control::query_internal_in`]).
pub(crate) struct Run<'a> {
    pub(crate) first: Option<&'a str>,
    pub(crate) sql: &'a str,
    pub(crate) as_: SqlAs,
    pub(crate) app: &'a str,
    pub(crate) db: &'a str,
    pub(crate) bound: Option<Bound>,
}

pub(crate) async fn run_sql(addr: SocketAddr, password: &str, pg_version: u32, run: Run<'_>, notices: &mut Vec<String>) -> Result<(Vec<tokio_postgres::SimpleQueryMessage>, bool)> {
    let Run { first, sql, as_, app, db, bound } = run;
    let db = if as_ == SqlAs::Internal { db } else { "main" };
    let conn = |user: &str, password: &str| {
        format!("host={} port={} user={user} password={password} dbname={db} connect_timeout=10 application_name='{app}'", addr.ip(), addr.port())
    };
    let catalog_only = crate::roles::catalog_only(pg_version);
    let connect = |info: String| async move {
        let (client, connection) = tokio_postgres::connect(&info, tokio_postgres::NoTls).await.map_err(|e| ControlError::Internal(e.into()))?;
        Ok::<_, ControlError>((client, tokio::spawn(told(connection))))
    };
    // Everything roll itself runs as the superuser resolves only the catalog's names and fires no
    // event trigger, and starts by taking back every event trigger's function that isn't a
    // superuser's (an app role that an older roll handed one could have rewritten it), with its
    // trigger disabled, and the same for a superuser's tables' triggers and rules: before 17 a connection can't turn event triggers off, and roll's DDL here
    // (a query role's `DROP OWNED`, the app role's objects) runs as a replica's, where one a
    // superuser set `ENABLE ALWAYS` or `ENABLE REPLICA` still fires.
    //
    // The operator's SQL is theirs: it keeps the database's path and triggers, as their own
    // connection would. So the take-back runs before it on a session of roll's own, or their DDL
    // (for a `login` trigger, their session; their writes, for a table's trigger or rule) would
    // run the app role's function as the superuser.
    // That session runs as the superuser and writes whatever the database's owner set (`role`,
    // `default_transaction_read_only`: `catalog_only`), resets the settings that would change who
    // the operator's session runs as or what it sees, and if it fails their SQL doesn't run.
    if as_ == SqlAs::Owner {
        let (roll, roll_conn) = connect(conn(SUPERUSER, password) + &format!(" options='{catalog_only}'")).await?;
        let took = roll.batch_execute(crate::roles::TAKE_BACK).await;
        close(roll, roll_conn, took.is_ok().then_some(&mut *notices)).await;
        took.map_err(|e| {
            ControlError::Invalid(format!(
                "before SQL runs as the superuser, roll takes the functions of event triggers, and of superusers' tables' triggers and rules, back from roles that aren't superusers, which failed: {}",
                pg_error_text(&e)
            ))
        })?;
    }
    let pinned = if as_ == SqlAs::Owner { String::new() } else { format!(" options='{catalog_only}'") };
    let (admin, admin_conn) = connect(conn(SUPERUSER, password) + &pinned).await?;
    if as_ != SqlAs::Owner
        && let Err(e) = admin.batch_execute(crate::roles::TAKE_BACK).await
    {
        close(admin, admin_conn, None).await;
        return Err(ControlError::Internal(anyhow::anyhow!("pinning roll's session: {}", pg_error_text(&e))));
    }
    if let Some(first) = first.filter(|_| as_ == SqlAs::Internal)
        && let Err(e) = admin.batch_execute(first).await
    {
        close(admin, admin_conn, Some(notices)).await;
        return Err(ControlError::Invalid(pg_error_text(&e)));
    }
    if matches!(as_, SqlAs::Owner | SqlAs::Internal) {
        let messages = simple(&admin, sql, bound).await;
        // The operator's session is theirs: nothing it says is roll's.
        close(admin, admin_conn, (as_ == SqlAs::Internal).then_some(&mut *notices)).await;
        return messages;
    }
    if admin.query_one("SELECT pg_is_in_recovery()", &[]).await.map(|r| r.get::<_, bool>(0)).unwrap_or(true) {
        close(admin, admin_conn, Some(notices)).await;
        return Err(ControlError::Invalid(match as_ {
            SqlAs::ReadOnly => "read-only SQL runs on a branch's primary endpoint, not a read replica".into(),
            _ => "SQL that may write runs on a branch's primary endpoint; on a read replica, send it read_only".into(),
        }));
    }
    let pw = crate::ids::random_string(32);
    // Sent as its SCRAM verifier, never the password: a statement that fails is logged with its
    // text, and this one would be a live login for ten minutes.
    let verifier = crate::roles::scram_verifier(&pw);
    let until = chrono_like_in(600);
    // Read-only SQL's role joins `roll_reader` alone ([`crate::roles::READER_SQL`]): `SELECT` on
    // the app's tables, none of an owner's rights (row security filters it; it can't signal the
    // app's sessions). A writer's joins the roles that own the app's objects, whose rights writes
    // need ([`crate::roles::OWNERS_SQL`]), and nothing else. Neither ever holds a predefined role:
    // `pg_read_all_data` reads every table, the catalogs' too (a subscription's `subconninfo`,
    // user mappings' options, `pg_authid`'s verifiers), and `pg_read_all_stats` every session's
    // statement. That's checked once the grants are made, whatever a role in between holds.
    let ro = as_ == SqlAs::ReadOnly;
    let role = format!("roll_{}_{}", if ro { "ro" } else { "wr" }, crate::ids::random_string(16));
    let made = async {
        if ro {
            // Kept where roll sets a database up (a branch's role, a write); a database from
            // before `roll_reader` gets it once, here. A read moves no owner and takes no lock.
            let has = admin.query_one("SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'roll_reader')", &[]).await?.get::<_, bool>(0);
            if !has {
                admin.batch_execute(crate::roles::READER_SQL).await?;
            }
        } else {
            admin.batch_execute(crate::roles::OWNER_SETUP_SQL).await?;
            // An `ALTER … OWNER` waits on the app's open transactions, and the app's queries would
            // queue behind it: a second for each lock, ten for all of them, then the write goes on
            // without the moves (the next write tries again). `roll_reader`'s catch-up grants take
            // no table's lock, but go under the same bounds. Each step has its own ten seconds, so
            // a write waits about 21 s at most before its SQL runs.
            admin.batch_execute("SET lock_timeout = '1s'; SET statement_timeout = '10s'").await?;
            for (step, what) in [(crate::roles::OWNER_MOVE_SQL, "taking the superuser's objects"), (crate::roles::READER_SQL, "granting roll_reader what's new")] {
                match admin.batch_execute(step).await {
                    Err(e) if matches!(e.code(), Some(c) if *c == tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE || *c == tokio_postgres::error::SqlState::QUERY_CANCELED) => {
                        tracing::info!(error = %pg_error_text(&e), "a write went on without {what}");
                    }
                    done => done?,
                }
            }
            admin.batch_execute("RESET lock_timeout; RESET statement_timeout").await?;
        }
        let v16 = admin.query_one("SELECT current_setting('server_version_num')::int >= 160000", &[]).await?.get::<_, bool>(0);
        let mut sql = format!(
            "CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS CONNECTION LIMIT 1 \
             PASSWORD '{verifier}' VALID UNTIL '{until}';"
        );
        // On 16 and later it can't SET ROLE to what it joins either: their rights, not their name.
        let rights = if v16 { " WITH INHERIT TRUE, SET FALSE" } else { "" };
        if ro {
            sql.push_str(&format!(
                " GRANT roll_reader TO {role}{rights}; ALTER ROLE {role} SET default_transaction_read_only = on; ALTER ROLE {role} SET statement_timeout = '60s';"
            ));
        } else {
            let owners: Vec<String> = admin.query(crate::roles::OWNERS_SQL, &[]).await?.iter().map(|r| r.get(0)).collect();
            for o in &owners {
                let quoted = format!("\"{}\"", o.replace('"', "\"\""));
                sql.push_str(&format!(" GRANT {quoted} TO {role}{rights};"));
            }
            // What it makes `roll_reader` reads, as what an owner makes (once there is one: its
            // first catch-up may have run out of time).
            if admin.query_one("SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'roll_reader')", &[]).await?.get::<_, bool>(0) {
                for what in ["SELECT ON TABLES", "SELECT ON SEQUENCES", "USAGE ON SCHEMAS"] {
                    sql.push_str(&format!(" ALTER DEFAULT PRIVILEGES FOR ROLE {role} GRANT {what} TO roll_reader;"));
                }
            }
            if as_ == (SqlAs::Writer { may_drop: false }) {
                sql.push_str(&format!(" GRANT roll_no_drop TO {role};"));
            }
        }
        // Its verifier, a login for ten minutes, isn't left in pg_stat_statements.
        sql.push(' ');
        sql.push_str(crate::roles::FORGET_PASSWORDS);
        admin.batch_execute(&sql).await?;
        let beyond = if ro {
            format!("SELECT r.rolname FROM pg_catalog.pg_roles r WHERE r.rolname NOT IN ('{role}', 'roll_reader') AND pg_catalog.pg_has_role('{role}', r.oid, 'MEMBER')")
        } else {
            format!(
                "SELECT r.rolname FROM pg_catalog.pg_roles r WHERE (r.rolsuper OR (r.rolname LIKE 'pg\\_%' AND r.rolname <> 'pg_database_owner')) \
                 AND r.rolname <> '{role}' AND pg_catalog.pg_has_role('{role}', r.oid, 'MEMBER')"
            )
        };
        Ok(admin.query(&beyond, &[]).await?.iter().map(|r| r.get::<_, String>(0)).collect::<Vec<_>>())
    };
    let refused = match made.await {
        Ok(beyond) if beyond.is_empty() => None,
        Ok(beyond) => Some(ControlError::Conflict(format!(
            "roll won't run this SQL: its role would hold {} through the roles it joins, which is more than {}. A role that owns the app's objects is a member of it: revoke that",
            beyond.join(", "),
            if ro { "reading the app's tables" } else { "the database's owners hold" }
        ))),
        Err(e) => Some(ControlError::Internal(anyhow::anyhow!("making the {} role: {}", if ro { "read-only" } else { "writer" }, pg_error_text(&e)))),
    };
    if let Some(e) = refused {
        // What it holds (a writer's default privileges) goes first, if it was made at all.
        let _ = admin.batch_execute(&format!("DROP OWNED BY {role}")).await;
        let _ = admin.batch_execute(&format!("DROP ROLE IF EXISTS {role}")).await;
        close(admin, admin_conn, Some(notices)).await;
        return Err(e);
    }
    let messages = match connect(conn(&role, &pw)).await {
        Ok((reader, reader_conn)) => {
            let m = if as_ == SqlAs::ReadOnly { read_only(&reader, sql, bound).await } else { simple(&reader, sql, bound).await };
            drop(reader);
            let _ = reader_conn.await;
            m
        }
        Err(e) => Err(e),
    };
    // A writer's objects stay, as the database's owner role's; whatever a reader made (a
    // temporary table goes with its session) goes with it.
    let keep = if matches!(as_, SqlAs::Writer { .. }) { format!("REASSIGN OWNED BY {role} TO roll_owner; ") } else { String::new() };
    if let Err(e) = admin.batch_execute(&format!("{keep}DROP OWNED BY {role}; DROP ROLE {role}")).await {
        tracing::warn!(role, error = %pg_error_text(&e), "dropping a query role");
    }
    close(admin, admin_conn, Some(notices)).await;
    messages
}

/// `secs` from now as a Postgres timestamp literal in UTC (`2026-11-12 19:05:30+00`).
fn chrono_like_in(secs: u64) -> String {
    let unix = (std::time::SystemTime::now() + std::time::Duration::from_secs(secs)).duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}+00", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// A statement's text (`col`, its first `n` characters) as roll shows another session's: never
/// one that could hold a password, fail-closed: `password` anywhere in it, any case (`ALTER ROLE
/// … PASSWORD`, `sslpassword=`, `PGPASSWORD=`, `DB_PASSWORD`, a `password_hash` column), or a URI's
/// `user:pw@host`.
fn shown(col: &str, n: usize) -> String {
    format!(
        "CASE WHEN {col} ~* 'password' OR {col} ~ '[[:alpha:]][[:alnum:]+.-]*://[^[:space:]/@]*:[^[:space:]/@]*@' \
         THEN '[not shown: a statement that holds a password]' ELSE pg_catalog.left({col}, {n}) END"
    )
}

/// Whether `u` (a `pg_roles` row, maybe null) is one of the database's own roles, whose
/// statements roll shows: never a superuser; one of the owners ([`crate::roles::OWNERS_SQL`]),
/// a role that is a member of one or of `roll_reader` (roll's query roles, roll secrets' link
/// roles), or a query role.
fn ours(u: &str) -> String {
    format!(
        "({u}.rolname LIKE 'roll\\_ro\\_%' OR {u}.rolname LIKE 'roll\\_wr\\_%' OR ({u}.oid IS NOT NULL AND NOT {u}.rolsuper AND EXISTS ( \
           SELECT 1 FROM pg_catalog.pg_roles o WHERE (o.rolname = 'roll_reader' OR o.rolname IN ({})) AND pg_catalog.pg_has_role({u}.oid, o.oid, 'MEMBER'))))",
        crate::roles::OWNERS_SQL
    )
}

/// A database's health in one read (Neon's `inspect_database`), as roll's own SQL
/// ([`Control::activity`]): every check's value, `ok` or `warn`, and what it means. Counts and
/// ages only, never a statement.
const HEALTH_SQL: &str = r#"SELECT name AS "check", value, status, detail FROM (
  SELECT 1 AS n, 'cache hit rate' AS name, coalesce(round(100.0 * sum(blks_hit) / nullif(sum(blks_hit) + sum(blks_read), 0), 1)::text || '%', 'no reads yet') AS value,
    CASE WHEN sum(blks_hit) + sum(blks_read) < 10000 OR 100.0 * sum(blks_hit) / (sum(blks_hit) + sum(blks_read)) >= 99 THEN 'ok' ELSE 'warn' END AS status,
    'reads served from memory (judged from 10,000 reads on); under 99% the working set doesn''t fit (a bigger compute, or fewer scans: postgres_slow_queries)' AS detail
  FROM pg_stat_database WHERE datname = current_database()
  UNION ALL
  SELECT 2, 'index hit rate', coalesce(round(100.0 * sum(idx_blks_hit) / nullif(sum(idx_blks_hit) + sum(idx_blks_read), 0), 1)::text || '%', 'no index reads yet'),
    CASE WHEN coalesce(sum(idx_blks_hit) + sum(idx_blks_read), 0) < 10000 OR 100.0 * sum(idx_blks_hit) / (sum(idx_blks_hit) + sum(idx_blks_read)) >= 99 THEN 'ok' ELSE 'warn' END,
    'index reads served from memory'
  FROM pg_statio_user_indexes
  UNION ALL
  SELECT 3, 'dead rows', coalesce(string_agg(relname || ' ' || n_dead_tup || ' (' || round(100.0 * n_dead_tup / nullif(n_live_tup + n_dead_tup, 0)) || '%)', ', ' ORDER BY n_dead_tup DESC), 'none'),
    CASE WHEN count(*) = 0 THEN 'ok' ELSE 'warn' END,
    'tables with 10,000 or more dead rows and over 20% of them: bloat until vacuum reclaims it'
  FROM (SELECT relname, n_dead_tup, n_live_tup FROM pg_stat_user_tables WHERE n_dead_tup >= 10000 AND n_dead_tup > 0.2 * (n_live_tup + n_dead_tup) ORDER BY n_dead_tup DESC LIMIT 5) d
  UNION ALL
  SELECT 4, 'oldest open transaction', coalesce(round(max(extract(epoch FROM now() - xact_start)))::text || ' s', 'none'),
    CASE WHEN coalesce(max(extract(epoch FROM now() - xact_start)), 0) < 300 THEN 'ok' ELSE 'warn' END,
    'a transaction open for minutes holds locks and keeps vacuum from cleaning up (postgres_activity shows whose)'
  FROM pg_stat_activity WHERE datname = current_database() AND xact_start IS NOT NULL AND pid <> pg_backend_pid()
  UNION ALL
  SELECT 5, 'idle in transaction', count(*)::text, CASE WHEN count(*) = 0 THEN 'ok' ELSE 'warn' END,
    'sessions that began a transaction and went quiet: they hold their locks'
  FROM pg_stat_activity WHERE datname = current_database() AND state LIKE 'idle in transaction%'
  UNION ALL
  SELECT 6, 'connections', count(*)::text || ' of ' || current_setting('max_connections'),
    CASE WHEN count(*) < 0.8 * current_setting('max_connections')::int THEN 'ok' ELSE 'warn' END,
    'client connections against the limit (a pooler, or fewer idle connections)'
  FROM pg_stat_activity WHERE backend_type = 'client backend'
  UNION ALL
  SELECT 7, 'transaction id age', age(datfrozenxid)::text, CASE WHEN age(datfrozenxid) < 500000000 THEN 'ok' ELSE 'warn' END,
    'past about 2 billion Postgres stops taking writes; vacuum freezes old rows'
  FROM pg_database WHERE datname = current_database()
  UNION ALL
  SELECT 8, 'database size', pg_size_pretty(pg_database_size(current_database())), 'ok', ''
) checks ORDER BY n"#;

fn pg_error_text(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(db) => format!("{}: {}", db.code().code(), db.message()),
        None => e.to_string(),
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub affected: u64,
}

/// What SQL on an endpoint answered ([`Control::query_tagged`]): each statement's result, and
/// what roll did to the database before it ran.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct QueryOutput {
    pub results: Vec<QueryResult>,
    pub notices: Vec<String>,
    /// The role [`SqlAs::AppOwner`] ran it as (the branch's own); `None` for any other.
    pub ran_as: Option<String>,
    /// Rows past [`Control::query_bounded`]'s bound were left out.
    pub cut: bool,
}

/// The proxy's view of the control plane. Wrapping the `Arc` lets `wake` start computes that
/// spawn background work (safekeepers, base backups).
pub struct ProxyRouter(pub Arc<Control>);

impl Router for ProxyRouter {
    async fn locate(&self, endpoint: &str, host: &str, peer: Option<SocketAddr>, spliced: bool) -> pg_proxy::Located {
        self.0.locate(endpoint, host, peer, spliced).await
    }

    async fn others(&self) -> Vec<Box<dyn pg_proxy::Io>> {
        self.0.others().await
    }

    async fn wake(&self, endpoint: &str, path: Path) -> std::result::Result<SocketAddr, RouteError> {
        let woken = match path {
            Path::Direct => self.0.ensure_running(endpoint).await.map(Some),
            Path::Pooled => self.0.wake_pooled(endpoint).await,
        };
        match woken {
            Ok(Some(addr)) => Ok(addr),
            Ok(None) => Err(RouteError::NoPooler(format!("this endpoint's compute has no pooler: {endpoint}-pooler isn't available; use the endpoint's direct URL"))),
            Err(ControlError::NotFound(_)) => Err(RouteError::NotFound(format!("endpoint {endpoint} does not exist"))),
            Err(e) => Err(RouteError::Unavailable(format!("endpoint {endpoint} could not start: {e}"))),
        }
    }

    async fn decoy(&self, endpoint: &str, user: &str, peer: Option<SocketAddr>) -> Option<Decoy> {
        let found = match self.0.store.decoy_at(endpoint, user) {
            Ok(found) => found?,
            Err(e) => {
                // Postgres refuses it anyway (`NOLOGIN`, no password): only the alert is lost.
                warn!(endpoint, error = %e, "looking up a decoy role failed");
                return None;
            }
        };
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        self.0.tell_decoy_login(&DecoyLogin { project_id: found.project_id, endpoint_id: endpoint.to_string(), role: user.to_string(), peer: peer.map(|p| p.ip()), at });
        let asked = std::time::Instant::now();
        let answers = self.0.answers(&self.0.config.image(found.pg_version), found.pg_version, found.running.map(|port| (endpoint, port))).await;
        let start = match found.running {
            Some(_) => Duration::ZERO,
            None => self.0.starts.lock().unwrap().get(endpoint).copied().unwrap_or(START_DEFAULT),
        };
        // Learning them (once per image) counts toward the wait.
        Some(Decoy { salt: found.salt, start: start.saturating_sub(asked.elapsed()), answers })
    }

    fn refuse(&self, _endpoint: &str, user: &str) -> Option<String> {
        (!self.0.config.tenant_superuser && user == SUPERUSER).then(|| {
            format!(
                "the project's superuser ({SUPERUSER}) doesn't sign in from outside here: connect as the branch's own role (its app_connection_uri; \
                 POST /v1/projects/<project>/branches/<branch>/app-role makes one)"
            )
        })
    }

    fn connection_opened(&self, endpoint: &str) {
        self.0.connection_opened(endpoint);
    }

    fn connection_closed(&self, endpoint: &str) {
        self.0.connection_closed(endpoint);
    }

    fn pooling(&self) -> bool {
        self.0.config.pooler.is_some()
    }

    fn touch(&self, endpoint: &str) {
        self.0.touch(endpoint);
    }
}
