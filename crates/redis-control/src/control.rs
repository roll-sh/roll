//! The Redis control plane: databases and their settings, branches, point-in-time restores,
//! read replicas, credentials, metering and the cost estimate. Serving is done by a
//! [`redis_server::node::Node`] whose catalog is this control plane's store.

use crate::store::{RedisDb, Replica, Store, UsageSample, UsageTotals};
use futures::future::BoxFuture;
use redis_engine::Config as EngineConfig;
use redis_engine::config::Policy;
use redis_server::node::{Catalog, DbSpec, Node, NodeConfig, Secret};
use redis_server::persist::{self, Objects, Shipper, ShipperConfig, Until};
use serde::Serialize;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(thiserror::Error, Debug)]
pub enum ControlError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    /// The database left this node before it was opened: nothing was done ([`redis_server::NotOpened`]).
    #[error("database is restarting; retry")]
    Moved,
    #[error("{0}")]
    Forbidden(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, ControlError>;

#[derive(Clone, Debug)]
pub struct RedisConfig {
    pub home: PathBuf,
    /// This node's name in object storage (segments are per node).
    pub node_name: String,
    pub region: String,
    /// Host and ports written into connection strings.
    pub public_host: String,
    /// Hostnames' suffix behind roll cloud's edge (`redis.us-east-1.roll.sh`): a database is
    /// `<id>.<domain>`, over TLS on 6379 and HTTPS. Connection strings use it when set.
    pub domain: Option<String>,
    pub resp_port: u16,
    pub http_port: u16,
    pub tls: bool,
    /// Group-commit interval for the durable log.
    pub flush_interval: Duration,
    /// How often unreferenced log segments and snapshots are looked for; they're deleted once
    /// found unreferenced twice this far apart. In a cluster, by one node at a time (the
    /// `redis-gc` singleton).
    pub gc_interval: Option<Duration>,
    /// A database moving to another node closes its connections over this long.
    pub handoff_spread: Duration,
    /// Commands that connect out reach public addresses only ([`NodeConfig::public_only`]).
    pub public_only: bool,
    /// Seals whom a database follows (`REPLICAOF`). Without it that isn't kept, and following ends with
    /// the database's stay on a node.
    pub keys: Option<roll_keyring::DeploymentKeys>,
    /// The memory that copies of servers outside may take while they're made, all of them on this node
    /// together ([`redis_server::copies`]).
    pub copies_mb: usize,
    pub defaults: Defaults,
    pub pricing: Pricing,
}

#[derive(Clone, Debug, Serialize)]
pub struct Defaults {
    pub max_memory_mb: i64,
    pub eviction_policy: String,
    pub idle_timeout_s: i64,
    pub history_retention_s: i64,
}

/// AWS list prices behind the cost estimate (us-east-1, on-demand, Graviton), and the AWS
/// managed service it replaces for comparison.
#[derive(Clone, Debug, Serialize)]
pub struct Pricing {
    /// r7g.large is 2 vCPU / 16 GiB at $0.1071/h → $0.0067 per GiB-hour, billed only while a
    /// database is loaded (scale to zero bills nothing).
    pub usd_per_gib_hour: f64,
    /// CPU per million commands (~100k simple commands/s per vCPU at $0.0535/vCPU-hour).
    pub usd_per_million_commands: f64,
    /// Snapshots and log on S3 Standard.
    pub usd_per_gb_month_s3: f64,
    /// Internet egress.
    pub usd_per_gb_out: f64,
    /// ElastiCache Serverless for Redis OSS / Valkey: $0.125/GB-hour (Valkey $0.084), with a
    /// 1 GB minimum, and $0.0034 per million ECPUs.
    pub elasticache_usd_per_gb_hour: f64,
    pub elasticache_usd_per_million_ecpu: f64,
    pub elasticache_min_gb: f64,
}

impl RedisConfig {
    pub fn local(home: PathBuf) -> Self {
        Self {
            home,
            node_name: "local".into(),
            region: "local".into(),
            public_host: "127.0.0.1".into(),
            domain: None,
            resp_port: 56380,
            http_port: 58080,
            tls: false,
            flush_interval: Duration::from_secs(1),
            gc_interval: Some(Duration::from_secs(3600)),
            handoff_spread: Duration::from_secs(2),
            public_only: false,
            keys: None,
            copies_mb: 2048,
            defaults: Defaults {
                max_memory_mb: 256,
                eviction_policy: "noeviction".into(),
                idle_timeout_s: 300,
                history_retention_s: 7 * 86_400,
            },
            pricing: Pricing {
                usd_per_gib_hour: 0.0067,
                usd_per_million_commands: 0.00015,
                usd_per_gb_month_s3: 0.023,
                usd_per_gb_out: 0.09,
                elasticache_usd_per_gb_hour: 0.125,
                elasticache_usd_per_million_ecpu: 0.0034,
                elasticache_min_gb: 1.0,
            },
        }
    }
}

pub struct Control {
    pub cfg: RedisConfig,
    pub store: Arc<Store>,
    /// Copies of servers outside take turns in it.
    pub copies: Arc<redis_server::copies::Copies>,
    /// So do an account's databases for the threads of their scripts ([`redis_server::long`]).
    pub places: Arc<redis_server::long::Places>,
    /// Databases whose copy waits for its turn: loading them went well so far ([`crate::following`]).
    pub(crate) in_line: Mutex<HashSet<String>>,
    pub node: Arc<Node>,
    pub shipper: Arc<Shipper>,
    /// The fleet this node is part of ([`Control::join`]); none on a node of its own.
    pub(crate) cluster: std::sync::OnceLock<Arc<roll_cluster::Cluster>>,
    /// Told of each branch made ([`Control::on_branch`]).
    on_branch: std::sync::OnceLock<OnBranch>,
}

/// [`Control::on_branch`]'s hook: `(parent, branch)`; an error undoes the branch.
pub type OnBranch = Box<dyn Fn(&RedisDb, &RedisDb) -> std::result::Result<(), String> + Send + Sync>;

/// Database settings a client may change.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct DbOptions {
    pub name: Option<String>,
    pub max_memory_mb: Option<i64>,
    pub eviction_policy: Option<String>,
    pub durability: Option<String>,
    pub idle_timeout_s: Option<i64>,
    pub history_retention_s: Option<i64>,
    /// [`RedisDb::protected`]: the gate asks `admin` to set it (a branch never is).
    pub protected: Option<bool>,
}

/// How long after a database was deleted nothing more of it is stored.
const SETTLED_S: i64 = 600;

const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";

fn random_string(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).expect("os randomness");
    bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", random_string(12))
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 63 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Serves the node's catalog from the store.
struct StoreCatalog(Arc<Store>);

impl Catalog for StoreCatalog {
    fn lookup(&self, id: &str) -> BoxFuture<'_, anyhow::Result<Option<DbSpec>>> {
        let spec = spec_for(&self.0, id);
        Box::pin(async move { spec })
    }
}

fn engine_config(d: &RedisDb) -> EngineConfig {
    let mut c = EngineConfig::default();
    let bytes = (d.max_memory_mb.max(1) as u64) << 20;
    c.maxmemory = bytes;
    c.maxmemory_cap = bytes;
    c.maxmemory_policy = Policy::parse(&d.eviction_policy).unwrap_or(Policy::NoEviction);
    c
}

pub(crate) fn spec_for(store: &Store, id: &str) -> anyhow::Result<Option<DbSpec>> {
    if let Some(d) = store.db(id)? {
        return Ok(Some(DbSpec {
            config: engine_config(&d),
            sync_writes: d.durability == "sync",
            idle_timeout: Some(Duration::from_secs(d.idle_timeout_s.max(0) as u64)),
            history_retention: Duration::from_secs(d.history_retention_s.max(0) as u64),
            ..DbSpec::new(d.id.clone(), d.password.clone())
        }));
    }
    if let Some(r) = store.replica(id)?
        && let Some(d) = store.db(&r.db_id)?
    {
        return Ok(Some(DbSpec {
            config: engine_config(&d),
            replica_of: Some(d.id.clone()),
            idle_timeout: Some(Duration::from_secs(d.idle_timeout_s.max(0) as u64)),
            secrets: vec![Secret { value: r.password.clone(), read_only: true }],
            ..DbSpec::new(r.id.clone(), r.password.clone())
        }));
    }
    Ok(None)
}

#[derive(Serialize)]
pub struct Cost {
    pub memory_usd: f64,
    pub compute_usd: f64,
    pub storage_usd: f64,
    pub egress_usd: f64,
    pub total_usd: f64,
    /// The same workload on ElastiCache Serverless (always on, 1 GB minimum).
    pub elasticache_serverless_usd: f64,
}

#[derive(Serialize)]
pub struct Usage {
    pub db_id: String,
    pub days: i64,
    #[serde(flatten)]
    pub totals: UsageTotals,
    /// Durable state in object storage (approximate: the in-memory dataset size).
    pub storage_bytes: i64,
    pub cost: Cost,
}

impl Control {
    /// A node of its own: the catalog is `redis.db` (SQLite) under the home directory.
    pub async fn new(cfg: RedisConfig, objects: Objects) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&cfg.home)?;
        let store = Store::sqlite(&cfg.home.join("redis.db"))?;
        Self::with_store(cfg, objects, store).await
    }

    /// A node on a catalog of `store`'s (the system database in a cluster). A `redis.db` this
    /// node kept on its own before is copied in first (what's there already stays), then set
    /// aside.
    pub async fn with_store(cfg: RedisConfig, objects: Objects, store: Store) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&cfg.home)?;
        let own = cfg.home.join("redis.db");
        if store.sql().backend() == code_sql::Backend::Postgres && own.exists() {
            let n = store.import(&Store::sqlite(&own)?)?;
            std::fs::rename(&own, cfg.home.join("redis.db.imported"))?;
            tracing::info!(databases = n, "redis: this node's own catalog joined the shared one");
        }
        let store = Arc::new(store);
        let seal = cfg.keys.as_ref().map(|k| Arc::new(crate::seal::Sealer::new(k)) as Arc<dyn redis_server::follows::Seal>);
        let shipper = Shipper::start(&cfg.node_name, objects, ShipperConfig { flush_interval: cfg.flush_interval, codec: Some(Arc::new(redis_server::RdbCodec)), seal, ..Default::default() }).await?;
        let copies = redis_server::copies::Copies::new(cfg.copies_mb << 20);
        let places = Arc::<redis_server::long::Places>::default();
        let node = Node::new(
            Arc::new(StoreCatalog(store.clone())),
            Some(shipper.clone()),
            NodeConfig {
                idle_timeout: Some(Duration::from_secs(cfg.defaults.idle_timeout_s as u64)),
                domain: cfg.domain.clone(),
                handoff_spread: cfg.handoff_spread,
                public_only: cfg.public_only,
                copies: Some(copies.clone()),
                places: places.clone(),
                ..Default::default()
            },
        );
        let control = Arc::new(Self { cfg, store, node, shipper, copies, places, cluster: Default::default(), on_branch: Default::default(), in_line: Default::default() });
        crate::following::count_copies(&control);
        control.clone().start_metering();
        let weak = Arc::downgrade(&control);
        tokio::spawn(async move {
            // At once: a server that stopped may have left some.
            while let Some(control) = weak.upgrade() {
                if let Err(e) = control.clear_gone().await {
                    tracing::warn!(error = %e, "clearing deleted redis databases from storage failed; trying again");
                }
                drop(control);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        tokio::spawn(crate::following::keep(Arc::downgrade(&control)));
        if let Some(every) = control.cfg.gc_interval {
            let weak = Arc::downgrade(&control);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    let Some(control) = weak.upgrade() else { return };
                    // One node per bucket at a time.
                    if !control.singleton("redis-gc").await {
                        continue;
                    }
                    if let Err(e) = control.expire_archives().await {
                        tracing::warn!(error = %e, "expiring redis restore archives failed");
                    }
                    let window = |id: &str| Some(control.store.db(id).ok()??.history_retention_s * 1000);
                    match persist::collect_garbage(control.objects(), every, window).await {
                        Ok(st) => tracing::info!(deleted = st.deleted, bytes = st.deleted_bytes, pending = st.unreferenced - st.deleted, "redis storage gc"),
                        Err(e) => tracing::warn!(error = %e, "redis storage gc failed"),
                    }
                }
            });
        }
        Ok(control)
    }

    pub fn objects(&self) -> &Objects {
        &self.shipper.objects
    }

    /// Delete the manifests of in-place restore archives (`<id>.<unix ms>`) older than their
    /// database's restore window; garbage collection then frees what only they used. Returns
    /// how many were deleted.
    pub async fn expire_archives(&self) -> anyhow::Result<usize> {
        let now_ms = redis_engine::util::now_ms();
        let mut n = 0;
        for (key, _) in self.objects().list("redis/db/").await? {
            let Some(id) = key.strip_prefix("redis/db/").and_then(|k| k.strip_suffix("/manifest.json")) else { continue };
            let Some((db, ms)) = id.rsplit_once('.') else { continue };
            let Ok(ms) = ms.parse::<i64>() else { continue };
            let window = self.store.db(db)?.map_or(0, |d| d.history_retention_s * 1000);
            if ms + window < now_ms {
                self.objects().delete(&key).await?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Takes what deleted databases, and branches that never came to be, left in storage; every
    /// node, every minute, until nothing is there. A database is forgotten only once nothing was
    /// found for [`SETTLED_S`]: a write on its way when it was deleted may still arrive.
    pub async fn clear_gone(&self) -> anyhow::Result<()> {
        let going = self.store.going(now())?;
        if going.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = going.iter().map(|(id, _)| id.as_str()).collect();
        let left = self.clear(&ids).await?;
        for (id, since) in &going {
            if !left.contains(id) && since + SETTLED_S < now() {
                self.store.gone(id)?;
            }
        }
        Ok(())
    }

    /// Deletes the manifests of `ids` (off the list) and of their restore archives, and answers
    /// whose it found, or couldn't unload. Only the manifests: branches may still use the
    /// snapshots and log, which garbage collection deletes once nothing does.
    async fn clear(&self, ids: &[&str]) -> anyhow::Result<HashSet<String>> {
        let mut left = HashSet::new();
        for id in ids {
            // A client that came back while it was being deleted, to it or to a replica of it.
            for loaded in self.node.replicas_of(id).iter().map(String::as_str).chain([*id]) {
                if let Err(e) = self.node.evict(loaded).await {
                    tracing::warn!(db = loaded, error = %e, "unloading a deleted redis database failed");
                    left.insert(id.to_string());
                }
            }
        }
        for (key, _) in self.objects().list("redis/db/").await? {
            let Some(name) = key.strip_prefix("redis/db/").and_then(|k| k.strip_suffix("/manifest.json")) else { continue };
            // A restore archive is `<id>.<archive>`.
            let id = name.split_once('.').map_or(name, |(id, _)| id);
            if ids.contains(&id) {
                left.insert(id.to_string());
                if let Err(e) = self.objects().delete(&key).await {
                    tracing::warn!(key, error = %e, "deleting a deleted redis database's manifest failed; trying again");
                }
            }
        }
        Ok(left)
    }

    /// [`Control::clear`] for one that just went, whoever waits for it. What fails is done by
    /// [`Control::clear_gone`].
    async fn clear_now(self: &Arc<Self>, id: &str) {
        let (control, id) = (self.clone(), id.to_string());
        let cleared = tokio::spawn(async move {
            if let Err(e) = control.clear(&[id.as_str()]).await {
                tracing::warn!(db = id, error = %e, "clearing a deleted redis database from storage failed; trying again");
            }
        });
        let _ = cleared.await;
    }

    /// `redis://` and HTTP connection details for a database or replica.
    pub fn connection(&self, id: &str, password: &str) -> serde_json::Value {
        let token = format!("{id}_{password}");
        if let Some(domain) = &self.cfg.domain {
            // Behind roll cloud's edge: a hostname per database, TLS, the standard ports.
            let host = format!("{id}.{domain}");
            return serde_json::json!({
                "redis_url": format!("rediss://default:{token}@{host}:6379"),
                "rest_url": format!("https://{host}"),
                "rest_token": token,
                "host": host,
                "port": 6379,
            });
        }
        let scheme = if self.cfg.tls { "rediss" } else { "redis" };
        let http = if self.cfg.tls { "https" } else { "http" };
        serde_json::json!({
            "redis_url": format!("{scheme}://default:{token}@{}:{}", self.cfg.public_host, self.cfg.resp_port),
            "rest_url": format!("{http}://{}:{}", self.cfg.public_host, self.cfg.http_port),
            "rest_token": token,
            "host": self.cfg.public_host,
            "port": self.cfg.resp_port,
        })
    }

    pub fn get(&self, id_or_name: &str) -> Result<RedisDb> {
        if let Some(d) = self.store.db(id_or_name)? {
            return Ok(d);
        }
        self.store.db_by_name(id_or_name)?.ok_or_else(|| ControlError::NotFound(format!("no Redis database {id_or_name}")))
    }

    pub fn list(&self) -> Result<Vec<RedisDb>> {
        Ok(self.store.dbs()?)
    }

    fn check(&self, d: &RedisDb) -> Result<()> {
        if !valid_name(&d.name) {
            return Err(ControlError::Invalid("name: 1-63 letters, digits, '-' or '_'".into()));
        }
        if !(1..=1 << 20).contains(&d.max_memory_mb) {
            return Err(ControlError::Invalid("max_memory_mb must be between 1 and 1048576".into()));
        }
        if Policy::parse(&d.eviction_policy).is_none() {
            return Err(ControlError::Invalid(format!("unknown eviction policy {}", d.eviction_policy)));
        }
        if d.durability != "async" && d.durability != "sync" {
            return Err(ControlError::Invalid("durability must be async or sync".into()));
        }
        if d.idle_timeout_s < 0 || d.history_retention_s < 0 {
            return Err(ControlError::Invalid("timeouts can't be negative".into()));
        }
        Ok(())
    }

    fn apply(mut d: RedisDb, o: DbOptions) -> RedisDb {
        if let Some(v) = o.name {
            d.name = v;
        }
        if let Some(v) = o.max_memory_mb {
            d.max_memory_mb = v;
        }
        if let Some(v) = o.eviction_policy {
            d.eviction_policy = v.to_ascii_lowercase();
        }
        if let Some(v) = o.durability {
            d.durability = v.to_ascii_lowercase();
        }
        if let Some(v) = o.idle_timeout_s {
            d.idle_timeout_s = v;
        }
        if let Some(v) = o.history_retention_s {
            d.history_retention_s = v;
        }
        if let Some(v) = o.protected {
            d.protected = v;
        }
        d
    }

    fn insert(&self, d: &RedisDb) -> Result<()> {
        self.check(d)?;
        if self.store.db_by_name(&d.name)?.is_some() {
            return Err(ControlError::Conflict(format!("a database named {} already exists", d.name)));
        }
        self.store.insert_db(d)?;
        Ok(())
    }

    pub fn create(&self, name: &str, o: DbOptions) -> Result<RedisDb> {
        let df = &self.cfg.defaults;
        let d = Self::apply(
            RedisDb {
                id: new_id("rdb"),
                name: name.to_string(),
                region: self.cfg.region.clone(),
                password: random_string(32),
                max_memory_mb: df.max_memory_mb,
                eviction_policy: df.eviction_policy.clone(),
                durability: "async".into(),
                idle_timeout_s: df.idle_timeout_s,
                history_retention_s: df.history_retention_s,
                parent_id: None,
                parent_at: None,
                created_at: now(),
                protected: false,
            },
            DbOptions { name: None, ..o },
        );
        self.insert(&d)?;
        Ok(d)
    }

    /// Change settings; loaded databases pick them up immediately (no restart).
    pub fn update(&self, id: &str, o: DbOptions) -> Result<RedisDb> {
        let old = self.get(id)?;
        if o.protected == Some(true) && old.parent_id.is_some() {
            return Err(ControlError::Invalid(format!("protected: {} is a branch, and a branch is never protected", old.name)));
        }
        let new_name = o.name.clone();
        let d = Self::apply(old.clone(), o);
        self.check(&d)?;
        if let Some(n) = new_name
            && n != old.name
            && self.store.db_by_name(&n)?.is_some()
        {
            return Err(ControlError::Conflict(format!("a database named {n} already exists")));
        }
        self.store.update_db(&d)?;
        self.node.set_idle_timeout(&d.id, Some(Duration::from_secs(d.idle_timeout_s as u64)));
        self.node.set_retention(&d.id, Duration::from_secs(d.history_retention_s as u64));
        let mut targets: Vec<String> = vec![d.id.clone()];
        targets.extend(self.store.replicas(&d.id)?.into_iter().map(|r| r.id));
        let cfg = engine_config(&d);
        for t in targets {
            if let Some(db) = self.node.get_loaded(&t) {
                let (max, cap, policy) = (cfg.maxmemory, cfg.maxmemory_cap, cfg.maxmemory_policy);
                for i in 0..db.shards.len() {
                    db.when_free(i, move |e| (e.cfg.maxmemory, e.cfg.maxmemory_cap, e.cfg.maxmemory_policy) = (max, cap, policy));
                }
                if t == d.id {
                    db.sync_writes.store(d.durability == "sync", Ordering::Relaxed);
                }
            }
        }
        Ok(d)
    }

    /// New password; current clients stay connected, new connections need the new one.
    pub fn rotate_password(&self, id: &str) -> Result<RedisDb> {
        let mut d = self.get(id)?;
        d.password = random_string(32);
        self.store.update_db(&d)?;
        Ok(d)
    }

    /// Deletes a database. Once it's off the list its data goes too, even if the caller goes away,
    /// storage fails or this node stops ([`Control::clear_gone`]).
    pub async fn delete(self: &Arc<Self>, id: &str) -> Result<()> {
        let d = self.get(id)?;
        let replicas = self.store.replicas(&d.id)?;
        for r in &replicas {
            self.evict_replica(&r.id, &d.id, false).await?;
        }
        self.node.evict(&d.id).await?;
        self.store.delete_db(&d.id, now())?;
        // (A client of theirs may have come back meanwhile. From now on none can.)
        for r in &replicas {
            if let Err(e) = self.evict_replica(&r.id, &d.id, true).await {
                tracing::warn!(db = d.id, replica = r.id, error = %e, "unloading a deleted redis database's replica failed; its node does it within a minute");
            }
        }
        self.clear_now(&d.id).await;
        Ok(())
    }

    /// Tell `f` of each branch made, after it's stored (rolld: it goes in its parent's workspace
    /// project, docs/members.md). Its error undoes the branch, which answers 503-like as
    /// `Internal`. Set once; later calls are ignored.
    pub fn on_branch(&self, f: OnBranch) {
        let _ = self.on_branch.set(f);
    }

    /// A new database with `parent`'s data as of `at` (Unix seconds, default now). Instant: the
    /// branch records which part of the parent's history it starts from (no data is copied).
    pub async fn branch(self: &Arc<Self>, parent: &str, name: &str, at: Option<i64>) -> Result<RedisDb> {
        let p = self.get(parent)?;
        if let Some(t) = at {
            self.check_window(&p, t).await?;
        }
        let d = RedisDb {
            id: new_id("rdb"),
            name: name.to_string(),
            password: random_string(32),
            parent_id: Some(p.id.clone()),
            parent_at: Some(at.unwrap_or_else(now)),
            created_at: now(),
            // A copy for a preview or a developer's work: never protected, whatever its parent is.
            protected: false,
            ..p.clone()
        };
        self.check(&d)?;
        if self.store.db_by_name(name)?.is_some() {
            return Err(ControlError::Conflict(format!("a database named {name} already exists")));
        }
        let until = at.map_or(Until::LATEST, |t| Until::time(t * 1000));
        self.store.begin_branch(&d.id, now())?;
        let made = self.node.branch(&p.id, &d.id, until).await.and_then(|_| self.store.insert_branch(&d));
        if let Err(e) = made {
            // Were this to fail too, its note is still there.
            if matches!(self.store.drop_branch(&d.id, now()), Ok(true)) {
                self.clear_now(&d.id).await;
            }
            return Err(e.into());
        }
        if let Some(Err(e)) = self.on_branch.get().map(|f| f(&p, &d)) {
            let _ = self.delete(&d.id).await;
            return Err(ControlError::Internal(anyhow::anyhow!("the branch couldn't go in its parent's project, so it wasn't made: {e}")));
        }
        Ok(d)
    }

    /// The oldest moment `d` can go back to (Unix seconds): its restore window, never before it
    /// was made, and never before the history that's kept (a database from before the log was kept
    /// past its first snapshot, or one whose window was shorter).
    pub async fn restorable_from(&self, d: &RedisDb) -> Result<i64> {
        let m = match self.shipper.manifest(&d.id) {
            Some(m) => Some(m),
            None => persist::read_manifest(self.objects(), &d.id).await?,
        };
        let kept = m.and_then(|m| m.oldest_ms()).map_or(0, |ms| (ms + 999).div_euclid(1000));
        Ok((now() - d.history_retention_s).max(d.created_at).max(kept))
    }

    async fn check_window(&self, d: &RedisDb, at: i64) -> Result<()> {
        if at > now() + 1 {
            return Err(ControlError::Invalid("that point in time is in the future".into()));
        }
        let oldest = self.restorable_from(d).await?;
        if at < oldest {
            return Err(ControlError::Invalid(format!("outside the restore window (earliest is {oldest})")));
        }
        Ok(())
    }

    /// Restore a database in place to `at` (Unix seconds). Clients are disconnected and
    /// reconnect to the restored state. The pre-restore state stays available: branch from the
    /// returned archive id to get it back. `archive`: its suffix, chosen by the caller: a retry
    /// with the same one and `at` changes nothing once it's done, and another restore can't have it
    /// (`Node::restore_in_place`).
    pub async fn restore(&self, id: &str, at: i64, archive: Option<&str>) -> Result<String> {
        if let Some(a) = archive
            && (a.is_empty() || a.len() > 64 || !a.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'))
        {
            return Err(ControlError::Invalid("archive: 1-64 of [a-z0-9-_]".into()));
        }
        let d = self.get(id)?;
        self.check_window(&d, at).await?;
        let done = self.node.restore_in_place(&d.id, Until::time(at * 1000), archive, d.history_retention_s * 1000).await;
        let archive = done.map_err(|e| if e.is::<redis_server::node::ArchiveTaken>() { ControlError::Conflict(e.to_string()) } else { e.into() })?;
        // It's done. Replicas, wherever they're served, load the restored history afresh. One that isn't
        // reached just now (it's moving, say) notices by itself a little later (`Follower::tail_storage`).
        match self.store.replicas(&d.id) {
            Ok(replicas) => {
                for r in replicas {
                    if let Err(e) = self.evict_replica(&r.id, &d.id, false).await {
                        tracing::info!(db = d.id, replica = r.id, error = %e, "a restored database's replica loads the restored history by itself");
                    }
                }
            }
            Err(e) => tracing::warn!(db = d.id, error = %e, "the replicas of a restored database weren't told"),
        }
        Ok(archive)
    }

    /// Unload replica `id` of database `of` on the node that serves it (here, or its owner in a cluster), whether they're on the list
    /// still or not. `waits`: also if it's moving just now.
    async fn evict_replica(&self, id: &str, of: &str, waits: bool) -> Result<()> {
        let Some(cluster) = self.cluster() else {
            self.node.evict(id).await?;
            return Ok(());
        };
        let uri = format!("{}?of={of}", crate::cluster::UNLOAD_REPLICA.replace("{id}", id));
        let req = axum::http::Request::post(uri).extension(roll_cluster::Own).body(axum::body::Body::empty()).map_err(anyhow::Error::from)?;
        let (key, here) = (crate::cluster::db_key(id, Some(of)), |_: axum::extract::Request| crate::cluster::unloaded(self, id));
        let resp = match waits {
            true => cluster.dispatch_waiting(&key, req, here).await,
            false => cluster.dispatch(&key, req, |req, guard| async move {
                let r = here(req).await;
                drop(guard);
                r
            }).await,
        };
        if !resp.status().is_success() {
            return Err(ControlError::Internal(anyhow::anyhow!("unloading replica {id}: {}", resp.status())));
        }
        Ok(())
    }

    pub fn replicas(&self, id: &str) -> Result<Vec<Replica>> {
        Ok(self.store.replicas(&self.get(id)?.id)?)
    }

    pub fn create_replica(&self, id: &str) -> Result<Replica> {
        let d = self.get(id)?;
        let r = Replica { id: new_id("rre"), db_id: d.id, region: self.cfg.region.clone(), password: random_string(32), created_at: now() };
        self.store.insert_replica(&r)?;
        Ok(r)
    }

    pub async fn delete_replica(&self, id: &str) -> Result<()> {
        let r = self.store.replica(id)?.ok_or_else(|| ControlError::NotFound(format!("no replica {id}")))?;
        self.node.evict(&r.id).await?;
        self.store.delete_replica(&r.id)?;
        // (As above.)
        self.node.evict(&r.id).await?;
        Ok(())
    }

    /// Scale to zero now.
    pub async fn unload(&self, id: &str) -> Result<bool> {
        let d = self.get(id)?;
        Ok(self.node.evict(&d.id).await?)
    }

    /// Live state of a read replica: loaded or not, its stream offset, and how far (in bytes of
    /// the write stream) it is behind its loaded primary.
    pub fn replica_status(&self, r: &Replica) -> serde_json::Value {
        match self.node.get_loaded(&r.id) {
            Some(db) => {
                let offset = db.stream_offset();
                let lag = self.node.get_loaded(&r.db_id).map(|p| p.stream_offset().saturating_sub(offset));
                serde_json::json!({
                    "state": "active",
                    "used_memory": db.used_memory(),
                    "connections": db.connections.load(Ordering::Relaxed),
                    "offset": offset,
                    "lag_bytes": lag,
                })
            }
            None => serde_json::json!({ "state": "idle" }),
        }
    }

    /// Live state of a database: loaded or not, memory, keys, clients.
    pub fn status(&self, id: &str) -> Result<serde_json::Value> {
        let d = self.get(id)?;
        Ok(match self.node.get_loaded(&d.id) {
            Some(db) => serde_json::json!({
                "state": "active",
                "used_memory": db.used_memory(),
                "keys": db.total_keys(),
                "connections": db.connections.load(Ordering::Relaxed),
                "commands": db.commands.load(Ordering::Relaxed),
                "idle_ms": db.idle_ms(),
                "durable_offset": db.durability.lock().as_ref().map(|d| *d.durable.borrow()),
                "offset": db.stream_offset(),
            }),
            None => serde_json::json!({ "state": "idle" }),
        })
    }

    /// Whether database `id` has history to restore through: its manifest is in object storage,
    /// or it's loaded here with writes its next flush puts there (a restore flushes first). A
    /// database nothing has written to yet has none, and a point-in-time restore of it fails.
    pub async fn has_history(&self, id: &str) -> Result<bool> {
        let d = self.get(id)?;
        if self.node.get_loaded(&d.id).is_some_and(|db| db.stream_offset() > 0) {
            return Ok(true);
        }
        let Some(shipper) = &self.node.shipper else { return Ok(false) };
        Ok(persist::read_manifest(&shipper.objects, &d.id).await?.is_some())
    }

    /// Run one command as the default user (dashboard console).
    pub async fn command(&self, id: &str, args: Vec<bytes::Bytes>) -> Result<redis_engine::Reply> {
        let d = self.get(id)?;
        if args.is_empty() {
            return Err(ControlError::Invalid("empty command".into()));
        }
        let spec = spec_for(&self.store, &d.id)?.ok_or_else(|| ControlError::NotFound(d.id.clone()))?;
        let db = self.node.open(&spec).await.map_err(|e| match e.downcast_ref() {
            Some(redis_server::node::Refused::Elsewhere(_)) => ControlError::Moved,
            _ => e.into(),
        })?;
        let user = db.acl.read().default_user();
        let session = redis_server::Session::new(db, user).ok_or(ControlError::Moved)?;
        let mut x = redis_server::exec::Detached::new(&session, "console");
        let mut replies = x.run(vec![args]).await.map_err(anyhow::Error::from)?;
        Ok(replies.pop().unwrap_or(redis_engine::Reply::Nil))
    }

    pub fn usage(&self, id: &str, days: i64) -> Result<Usage> {
        let d = self.get(id)?;
        let since = now() - days * 86_400;
        let totals = self.store.usage_since(&d.id, since)?;
        let p = &self.cfg.pricing;
        let storage_bytes = self.node.get_loaded(&d.id).map_or(totals.peak_memory_bytes, |db| db.used_memory() as i64);
        let gb = |b: i64| b as f64 / 1e9;
        let months = days as f64 / 30.0;
        let memory_usd = totals.gib_hours * p.usd_per_gib_hour;
        let compute_usd = totals.commands as f64 / 1e6 * p.usd_per_million_commands;
        let storage_usd = gb(storage_bytes) * p.usd_per_gb_month_s3 * months;
        let egress_usd = gb(totals.net_out_bytes) * p.usd_per_gb_out;
        let hours = days as f64 * 24.0;
        let ec_gb = (totals.peak_memory_bytes as f64 / 1e9).max(p.elasticache_min_gb);
        let elasticache = ec_gb * hours * p.elasticache_usd_per_gb_hour + totals.commands as f64 / 1e6 * p.elasticache_usd_per_million_ecpu + egress_usd;
        let total_usd = memory_usd + compute_usd + storage_usd + egress_usd;
        Ok(Usage {
            db_id: d.id,
            days,
            totals,
            storage_bytes,
            cost: Cost { memory_usd, compute_usd, storage_usd, egress_usd, total_usd, elasticache_serverless_usd: elasticache },
        })
    }

    /// Sample loaded databases every minute: loaded time, memory, commands, traffic.
    fn start_metering(self: Arc<Self>) {
        let weak = Arc::downgrade(&self);
        tokio::spawn(async move {
            let mut last: std::collections::HashMap<String, (u64, u64, u64)> = Default::default();
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            tick.tick().await;
            loop {
                tick.tick().await;
                let Some(c) = weak.upgrade() else { return };
                if let Err(e) = c.sample(&mut last) {
                    tracing::warn!(error = %e, "redis metering failed");
                }
            }
        });
    }

    /// One metering sample (also called by tests).
    pub fn sample(&self, last: &mut std::collections::HashMap<String, (u64, u64, u64)>) -> anyhow::Result<()> {
        let at = now();
        for db in self.node.loaded() {
            let cur = (db.commands.load(Ordering::Relaxed), db.net_in.load(Ordering::Relaxed), db.net_out.load(Ordering::Relaxed));
            let prev = last.get(&db.id).copied().unwrap_or_default();
            // A reload resets counters.
            let delta = |c: u64, p: u64| if c >= p { c - p } else { c } as i64;
            // Replicas are metered against their database.
            let owner = match self.store.replica(&db.id)? {
                Some(r) => r.db_id,
                None => db.id.clone(),
            };
            let sample = UsageSample {
                at,
                seconds: 60,
                mem_bytes: db.used_memory() as i64,
                commands: delta(cur.0, prev.0),
                net_in: delta(cur.1, prev.1),
                net_out: delta(cur.2, prev.2),
            };
            // What isn't written is in the next sample.
            self.store.record_usage(&owner, &sample)?;
            last.insert(db.id.clone(), cur);
        }
        Ok(())
    }
}
