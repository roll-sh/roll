//! The roll search control plane: clusters and their settings, credentials, branches (now or
//! at a point in time), unloading, the request console, metering and the cost estimate.
//!
//! Serving is done by a [`search_server::Node`] built here: its [`Catalog`] is this control
//! plane's store ([`SqlCatalog`]), its metadata and shards live in a [`search_store::Store`] on
//! the node's object storage (documents are durable: WAL group commits, segments, manifests),
//! and its lifecycle hooks feed the [`Meter`]. A cluster's name is its identity on the node (the
//! Basic auth user, the host label under `--search-domain`, `cluster_name`, its key in object
//! storage), so names are immutable and limited to DNS labels; the API also accepts the
//! generated id.
//!
//! The password is returned when a cluster is created and when it is rotated, and never
//! otherwise. The node compares presented secrets in constant time against the catalog's.
//!
//! Changing a cluster (password, settings, delete) takes effect on the node before the call
//! returns, also when a request is waking the cluster at that moment ([`crate::wake`]): every
//! change is serialized with applying it to the loaded instance (`specs`), and waits for wakes
//! that may have read the old description. Limits and credentials apply live (the node resizes
//! a cluster's permits in place); what the engine fixes when a cluster opens (its dialect and
//! the `destructive_requires_name` default) changes by a reload, done as soon as no request
//! runs.
//!
//! **On a fleet** ([`Control::join`], `crate::cluster`): every node shares the catalog (the
//! system database), each cluster is served by the holder of its roll-cluster lease, calls about
//! a cluster run on its owner, and writes are acknowledged once in object storage. Garbage
//! collection runs on one node at a time (`singleton:search-gc`).

use crate::claims::{Held, Lapsed, Moment};
use crate::meter::{Meter, MeterHooks, engine_figures, index_figures, now_ms};
use crate::pricing::{Cost, Pricing};
pub mod app_preset;
mod browser_keys;
pub use browser_keys::{NewBrowserKey, Revoked};

use crate::store::{Caps, CorsSettings, DeletedCluster, Inserted, IpRule, Over, Recorded, SearchCluster, Store, UsageTotals};
pub use crate::wake::SqlCatalog;
use crate::wake::{ControlHooks, GuardedStores, LOAD_WAIT, Wakes};
use base64::Engine;
use bytes::Bytes;
use parking_lot::Mutex;
use search_es::{Dialect, EsRequest, EsResponse};
use search_server::node::{Loaded, OpenError};
use search_server::{ClusterSpec, Credential, Node, NodeConfig, ObjectStores};
use search_store::{Objects, StoreConfig, WalConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

#[derive(thiserror::Error, Debug)]
pub enum ControlError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    /// A request body over the limit (HTTP 413).
    #[error("{0}")]
    TooLarge(String),
    /// Refused to this caller (HTTP 403): roll secrets wouldn't let them reveal a reference.
    #[error("{0}")]
    Forbidden(String),
    /// Waits on another person's approval (HTTP 403 with its `code`, and a lasting one's
    /// `lasting` and `project`, to ask with).
    #[error("{0}")]
    ApprovalRequired(Box<roll_auth::approval::Approval>),
    /// Too much of something runs at once (HTTP 429): try again later.
    #[error("{0}")]
    Busy(String),
    /// Something it depends on can't answer now (HTTP 503): try again.
    #[error("{0}")]
    Unavailable(String),
    /// A reset that was recorded but isn't in place: dropped (HTTP 409, final: the branch stays
    /// as it was) or still pending (HTTP 503: the branch's next load applies it). The answer's
    /// `reset` says which, so a caller never tells them apart from other 409s and 503s by text.
    #[error("{message}")]
    NotReset { pending: bool, message: String },
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, ControlError>;

#[derive(Clone, Debug)]
pub struct SearchConfig {
    /// `search.db` and the local cache (`cache/`).
    pub home: PathBuf,
    /// This node's id in object storage (names its WAL objects) and `GET /` `name`.
    pub node_name: String,
    pub region: String,
    /// Host and port written into cluster URLs.
    pub public_host: String,
    pub http_port: u16,
    pub tls: bool,
    /// Where clients reach the clusters when that isn't this node's listener (a load balancer
    /// in front of a fleet): its scheme, host and port go into
    /// cluster URLs instead of `public_host`, `http_port` and `tls`.
    pub public_url: Option<String>,
    /// With a domain, clusters are reached at `<name>.<domain>` (TLS SNI or `Host` routing).
    pub domain: Option<String>,
    /// Default idle time before a cluster unloads (a cluster's own `idle_timeout_s` wins).
    pub idle_unload: Duration,
    /// How follower indices are driven (cross-cluster replication: how often they look at
    /// their leaders, how often they write their cursor).
    pub follow: search_server::persist::FollowConfig,
    /// Local disk cache budget for segments.
    pub cache_bytes: u64,
    /// Acknowledge writes once the WAL is in object storage (ephemeral disks; always on in a
    /// fleet).
    pub sync_objects: bool,
    /// Point-in-time window a cluster has unless it sets its own (`--search-history`): its
    /// replaced commit points and states stay this long, so it can be branched or reset to any
    /// moment inside it.
    pub history_retention: Duration,
    /// The longest window a cluster may set (`--search-history-max`; at least `history_retention`,
    /// which it is by default). A window longer than the node's default also keeps the node's
    /// shared WAL that long, which no one is billed for: the operator's call.
    pub history_max: Duration,
    /// Days of daily snapshots the policy every new cluster gets keeps (`--search-backup-days`;
    /// 0: new clusters get no policy). Needs `default_repository`.
    pub default_backup_days: u32,
    /// Garbage collection of unreferenced segments and WAL files.
    pub gc_interval: Option<Duration>,
    /// How long a deleted cluster's storage is kept for restoring (`--search-deleted-retention-days`;
    /// zero: deleted at once).
    pub deleted_retention: Duration,
    /// How often deleted clusters whose window ended are purged ([`Control::purge_deleted`];
    /// `None`: never in the background).
    pub purge_interval: Option<Duration>,
    /// How long a restore's or purge's claim on a deleted cluster holds unless it's renewed, before
    /// another node may take it over (the node that held it died). One that can't renew it for a
    /// third of this gives up by itself, so every node needs the same.
    pub claim_ttl: Duration,
    /// The clocks claims go by; tests move them by hand.
    pub claim_clock: crate::claims::Clock,
    /// How often the node wakes sleeping clusters whose background jobs came due
    /// ([`Control::start_job_wakes`]; `None`: never).
    pub job_wake_interval: Option<Duration>,
    /// Sleeping clusters this node wakes a minute to reseal their secrets after a deployment-key
    /// rotation, one after the other (`crate::reseal`; rolld's `--search-reseal-wakes-per-minute`).
    pub reseal_wakes_per_minute: usize,
    /// How often, at most, a sleeping cluster's linked stream topic is looked at, and the first
    /// step of a failing or unproductive link's backoff (to an hour; `crate::streams`). One minute.
    pub stream_wake_look: Duration,
    /// How often loaded clusters are metered (and health alerts evaluated, `crate::alerts`).
    pub metering_interval: Duration,
    /// Alerts may be sent to private addresses (local development and tests only).
    pub alerts_allow_private: bool,
    /// The wait after an alert delivery's first failed try (tripled after each next one), and
    /// after an export's first failed batch (`crate::exports`).
    pub alert_retry: Duration,
    /// Exports may be sent to private addresses and plain http (local development and tests
    /// only).
    pub exports_allow_private: bool,
    /// Publish Elasticsearch's test cluster features, so the YAML REST suites can run against
    /// clusters made through the API (`search-yaml run --cluster-hook`). Test deployments only.
    pub test_features: bool,
    /// Node settings every cluster reports (Elasticsearch's `-E`, e.g. `path.repo`).
    pub node_settings: Vec<(String, String)>,
    /// How often a loaded cluster's figures (docs, stored bytes) are re-read from storage.
    pub stats_interval: Duration,
    /// Memory all loaded clusters may hold together (`None`: no node budget).
    pub memory_budget: Option<u64>,
    /// Memory documents being inverted may add to every cluster's indexing buffers at once
    /// (`search_server::NodeConfig::max_analysis_bytes`; `None`: derived from `memory_budget`).
    pub max_analysis_bytes: Option<usize>,
    /// Without a sealer, keep the secrets clients give in the clusters in the clear instead of
    /// refusing them (`search_es::ClusterConfig::unsealed_secrets`): local development only.
    pub unsealed_secrets: bool,
    /// Request body bytes all clusters together may have in flight on this node, on top of
    /// each cluster's own budget (twice its `max_body_mb`); past it, 429 (`None`: no node
    /// budget).
    pub max_in_flight_bytes: Option<usize>,
    /// The catalog in a Postgres database every node of a fleet shares (rolld's system
    /// database; `None`: `search.db` under `home`).
    pub catalog: Option<String>,
    /// Connections the catalog's Postgres pool may open (rolld's share of the system database).
    pub catalog_connections: usize,
    /// Certificates to trust for it besides the system's (rolld: `ROLL_CODE_DB_CA`).
    pub catalog_ca: Option<PathBuf>,
    pub defaults: Defaults,
    pub pricing: Pricing,
    /// The deployment's key (rolld: `ROLL_SECRET_KEY`). It seals the secrets clients give the
    /// clusters (watch passwords, connector and Fleet secrets, `s3` repository credentials,
    /// remotes' API keys) and clusters' own passwords in the catalog. `None`: those secrets are
    /// refused (kept as given with `unsealed_secrets`), and passwords are sealed with a key of
    /// this node's own ([`node_key`], `<home>/key`; what it sealed is sealed again with the
    /// deployment's key once there is one); a catalog in Postgres (`catalog`) needs it.
    pub sealer: Option<Arc<search_es::seal::Sealer>>,
    /// The name every cluster's default snapshot repository has (`found-snapshots`, as on
    /// Elastic Cloud): an `s3` repository on roll's own object storage, so `_snapshot` and
    /// snapshot lifecycle policies work without registering one. `None`: no default repository.
    pub default_repository: Option<String>,
    /// What a signed-in person who isn't an admin may own (rolld:
    /// `--search-max-clusters-per-person`, `--search-max-always-on-per-person`; 0: no cap).
    pub person_caps: Caps,
    /// How long and how much each cluster's security audit log keeps (rolld:
    /// `--search-audit-retention-days`, `--search-audit-max-mb`).
    pub audit: search_server::audit::AuditConfig,
    /// The node's embedding pool (`multilingual-e5-small` for the E5 inference endpoints;
    /// rolld: `--search-embed-*`), its CPU metered to each cluster as inference. `None`: E5
    /// endpoints answer as on a cluster without ML nodes.
    pub embed: Option<search_server::embed::EmbedConfig>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Defaults {
    pub flavor: String,
    pub idle_timeout_s: i64,
    pub max_in_flight: i64,
    pub max_body_mb: i64,
    pub destructive_requires_name: bool,
}

impl SearchConfig {
    pub fn local(home: PathBuf) -> Self {
        Self {
            home,
            node_name: "local".into(),
            region: "local".into(),
            public_host: "127.0.0.1".into(),
            http_port: 59200,
            tls: false,
            public_url: None,
            domain: None,
            idle_unload: Duration::from_secs(300),
            follow: search_server::persist::FollowConfig::default(),
            cache_bytes: 10 << 30,
            sync_objects: false,
            history_retention: Duration::from_secs(86_400),
            // Longer windows are the operator's to allow: the node's WAL is shared, and a cluster's
            // window keeps it (unbilled) as long.
            history_max: Duration::from_secs(86_400),
            default_backup_days: 0,
            gc_interval: Some(Duration::from_secs(3600)),
            deleted_retention: Duration::from_secs(7 * 86_400),
            purge_interval: Some(Duration::from_secs(600)),
            claim_ttl: Duration::from_secs(15 * 60),
            claim_clock: Default::default(),
            job_wake_interval: Some(Duration::from_secs(15)),
            reseal_wakes_per_minute: crate::reseal::WAKES_PER_PASS,
            stream_wake_look: Duration::from_secs(60),
            metering_interval: Duration::from_secs(60),
            alerts_allow_private: false,
            alert_retry: Duration::from_secs(30),
            exports_allow_private: false,
            test_features: false,
            node_settings: Vec::new(),
            stats_interval: Duration::from_secs(600),
            memory_budget: None,
            max_in_flight_bytes: None,
            unsealed_secrets: false,
            max_analysis_bytes: None,
            catalog: None,
            catalog_connections: 8,
            catalog_ca: None,
            defaults: Defaults {
                flavor: "elasticsearch".into(),
                idle_timeout_s: 300,
                max_in_flight: 64,
                max_body_mb: 100,
                // Elasticsearch's default.
                destructive_requires_name: true,
            },
            pricing: Pricing::default(),
            sealer: None,
            default_repository: Some("found-snapshots".into()),
            person_caps: Caps { clusters: 50, always_on: 2 },
            audit: search_server::audit::AuditConfig::default(),
            embed: None,
        }
    }
}

/// Settings a client may set on create and change later.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ClusterOptions {
    /// `elasticsearch` or `opensearch`.
    pub flavor: Option<String>,
    /// Seconds without requests before unloading; 0 keeps the cluster loaded.
    pub idle_timeout_s: Option<i64>,
    pub max_in_flight: Option<i64>,
    pub max_body_mb: Option<i64>,
    pub destructive_requires_name: Option<bool>,
    /// Who may reach the data plane: CIDRs or addresses, each a string or `{cidr, description?}`
    /// (at most [`search_server::allow::MAX_ENTRIES`]); `[]` opens the cluster to anyone again.
    pub ip_allowlist: Option<Vec<IpRuleInput>>,
    /// Which web pages may call the cluster from a browser (`http.cors.*`); `null` or no
    /// `allow_origin` turns CORS off.
    #[serde(default, deserialize_with = "present")]
    pub cors: Option<Option<CorsSettings>>,
    /// Requests per minute all its browser keys may make together; `null`: the node's default.
    #[serde(default, deserialize_with = "present")]
    pub browser_per_minute: Option<Option<i64>>,
    /// The most a UTC month may cost, in US dollars, before the cluster stops taking billable
    /// work (`crate::spend`); `null`: no cap (the default).
    #[serde(default, deserialize_with = "present")]
    pub spend_cap_usd: Option<Option<f64>>,
    /// The cluster's `reindex.remote.whitelist`: `host:port` patterns (`*` matches any run of
    /// characters) reindex from remote may read, at most [`MAX_WHITELIST`]; `[]`: none.
    pub reindex_whitelist: Option<Vec<String>>,
    /// Whether only a project's admins and owners change its data (a developer's default doesn't
    /// reach it). A branch is never protected.
    pub protected: Option<bool>,
    /// Its point-in-time window in seconds (0 to the node's maximum); `null`: the node's default.
    #[serde(default, deserialize_with = "present")]
    pub history_s: Option<Option<i64>>,
    /// Only `null`: keep a reset's undo copy instead of deleting it at its `expires_at`.
    #[serde(default, deserialize_with = "present")]
    pub expires_at: Option<Option<i64>>,
    /// On create only: `false` makes it without the daily snapshot policy new clusters get
    /// ([`DEFAULT_POLICY`]).
    pub backups: Option<bool>,
}

/// The snapshot policy a new cluster gets (`SearchConfig::default_backup_days`): its id in
/// `_slm/policy` (`_plugins/_sm/policies` on an OpenSearch-flavor cluster), as Elastic Cloud
/// names the one it makes.
pub const DEFAULT_POLICY: &str = "cloud-snapshot-policy";

/// The most patterns a cluster's reindex whitelist holds.
pub const MAX_WHITELIST: usize = 64;

/// A reindex whitelist as given, checked: `host:port` patterns of letters, digits, `.`, `-`,
/// `_`, `*` and an IPv6 literal's brackets and colons, each at most 260 characters.
pub fn whitelist_patterns(given: Vec<String>) -> Result<Vec<String>> {
    if given.len() > MAX_WHITELIST {
        return Err(ControlError::Invalid(format!("reindex_whitelist: at most {MAX_WHITELIST} entries")));
    }
    let mut out: Vec<String> = Vec::with_capacity(given.len());
    for g in given {
        let p = g.trim().to_ascii_lowercase();
        let ok = p.len() <= 260
            && p.rsplit_once(':').is_some_and(|(h, port)| !h.is_empty() && !port.is_empty() && (port == "*" || port.parse::<u16>().is_ok()))
            && p.chars().all(|c| c.is_ascii_alphanumeric() || ".-_*:[]".contains(c));
        if !ok {
            return Err(ControlError::Invalid(format!("reindex_whitelist: [{}] isn't a host:port pattern", g.chars().take(80).collect::<String>())));
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(out)
}

/// A field that was given, `null` included (`Some(None)`), apart from one left out (`None`).
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// CORS settings as given: checked as the node reads them and kept as browsers send origins
/// (`None`: off).
fn cors_settings(given: Option<CorsSettings>) -> Result<Option<CorsSettings>> {
    let Some(g) = given.filter(|g| !g.allow_origin.is_empty()) else { return Ok(None) };
    let cors = search_server::cors::Cors::new(&g.allow_origin, g.allow_methods.as_deref(), g.allow_headers.as_deref(), g.max_age).map_err(|e| ControlError::Invalid(format!("cors: {e}")))?;
    Ok(Some(CorsSettings { allow_origin: cors.origins().iter().map(|o| o.as_written()).collect(), ..g }))
}

/// An allowlist entry as given (roll apps' `allow_ips` take the same).
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum IpRuleInput {
    Cidr(String),
    Rule(IpRuleFields),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpRuleFields {
    pub cidr: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// The most characters an allowlist entry's description may have.
const DESCRIPTION_CHARS: usize = 200;

/// An allowlist as given, checked and made canonical.
pub(crate) fn ip_rules(given: Vec<IpRuleInput>) -> Result<Vec<IpRule>> {
    if given.len() > search_server::allow::MAX_ENTRIES {
        return Err(ControlError::Invalid(format!("ip_allowlist: at most {} entries", search_server::allow::MAX_ENTRIES)));
    }
    given
        .into_iter()
        .map(|g| {
            let (cidr, description) = match g {
                IpRuleInput::Cidr(c) => (c, None),
                IpRuleInput::Rule(r) => (r.cidr, r.description),
            };
            let net = search_server::allow::parse_cidr(&cidr).map_err(|e| ControlError::Invalid(format!("ip_allowlist: {e}")))?;
            let description = description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
            if description.as_ref().is_some_and(|d| d.chars().count() > DESCRIPTION_CHARS || d.chars().any(char::is_control)) {
                return Err(ControlError::Invalid(format!("ip_allowlist: a description is one line of at most {DESCRIPTION_CHARS} characters")));
            }
            Ok(IpRule { cidr: net.to_string(), description })
        })
        .collect::<Result<Vec<IpRule>>>()
        // A network given twice is kept once, as it was first given.
        .map(|rules| {
            let mut seen = std::collections::HashSet::new();
            rules.into_iter().filter(|r| seen.insert(r.cidr.clone())).collect()
        })
}

/// One REST request through the console, borrowed from the bytes it was read from (the body
/// is sent as a slice of them, never copied).
#[derive(Clone, Debug, Deserialize)]
pub struct ConsoleRequest<'a> {
    pub method: String,
    /// `/index/_search?q=…`
    pub path: String,
    /// A JSON value is sent as JSON, byte for byte as the client wrote it (key order and
    /// number spelling matter: Elasticsearch stores `_source` exactly as sent); a string is sent
    /// as is (NDJSON for `_bulk`).
    #[serde(default, borrow)]
    pub body: Option<&'a serde_json::value::RawValue>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

impl<'a> ConsoleRequest<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<ConsoleRequest<'a>> {
        serde_json::from_slice(bytes).map_err(|e| ControlError::Invalid(format!("invalid request: {e}")))
    }

    /// The bytes the request sends, out of `whole` (what [`ConsoleRequest::parse`] read):
    /// nothing for no body or `null`, a string's contents, or any other JSON value exactly as
    /// written, as a slice of `whole`.
    pub fn body_in(&self, whole: &Bytes) -> Result<Bytes> {
        let Some(text) = self.body.map(|r| r.get().trim()) else { return Ok(Bytes::new()) };
        if text == "null" {
            return Ok(Bytes::new());
        }
        if text.starts_with('"') {
            let s: String = serde_json::from_str(text).map_err(|e| ControlError::Invalid(format!("body: {e}")))?;
            return Ok(Bytes::from(s));
        }
        Ok(whole.slice_ref(text.as_bytes()))
    }

    /// Whether the request answers or sets a credential on cluster `c`, decided on the API the
    /// cluster's router picks for it ([`search_es::routes::handles_credentials`]).
    pub fn handles_credentials(&self, c: &SearchCluster) -> bool {
        search_es::routes::handles_credentials(dialect(&c.flavor).unwrap_or(Dialect::Elasticsearch), &self.method, self.path.trim())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ConsoleResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// The response body as the cluster sent it (UTF-8, lossy), so JSON keeps Elasticsearch's
    /// key order; empty for HEAD.
    pub body: String,
    /// The body is JSON (`Content-Type` says so).
    pub json: bool,
    pub took_ms: u64,
    /// The body was longer than [`CONSOLE_MAX_BODY`] and was cut (returned as text).
    pub truncated: bool,
}

/// Longest response body the console returns.
pub const CONSOLE_MAX_BODY: usize = 4 << 20;

/// What a console request answers: the cluster's answer in the console's envelope, or, for an
/// answer the cluster streams (`_inference/…/_stream`), that stream as it comes.
pub enum ConsoleAnswer {
    Whole(ConsoleResponse),
    Stream { status: u16, headers: Vec<(String, String)>, body: search_es::rest::Streamed },
}

/// What an "always on" idle timeout becomes on the node (a century).
const ALWAYS_ON: Duration = Duration::from_secs(100 * 365 * 86_400);

const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// `e` from work under a claim, which a person hears about when it was given up.
fn gave_up(what: &str, e: anyhow::Error) -> ControlError {
    if e.is::<Lapsed>() {
        return ControlError::Conflict(format!("{what} hung for too long and was given up: try again in 10 minutes"));
    }
    ControlError::Internal(e)
}

/// What a failed restore or branch leaves under the name it took.
enum Left {
    /// Nothing of its own.
    Nothing,
    /// What it copied.
    Copied,
    /// Perhaps an earlier restore's copy, a cluster that is live after all, or writes still on their
    /// way: not its to clear, and the name stays reserved.
    Unknown,
}

/// Most revokes a deleted cluster keeps for its restore ([`Control::delete_key`]).
const MAX_KEPT_REVOKES: i64 = 1000;

/// Why a name can't be had, whoever has it or had it: another tenant's cluster, live or deleted, is
/// never told apart.
const NOT_FREE: &str = "That name isn't free";

fn not_free() -> ControlError {
    ControlError::Conflict(NOT_FREE.into())
}

/// The name a deleted cluster's storage is kept under: never a cluster name (those have no `_`),
/// and new for every delete, so a copy from an earlier delete of the same cluster is never
/// mixed in.
fn kept_name(id: &str) -> String {
    format!("deleted_{id}_{}", random_string(8))
}

/// Branches' parents' states, from the catalog (the parent's name, live or kept after a delete)
/// and object storage: its current state and its oldest kept one, the closest to when a branch
/// was made ([`search_es::seal::Lineage`]). A branch's own history isn't read: once it's pruned,
/// its oldest state can hold secrets the branch made.
struct CatalogLineages {
    store: Arc<Store>,
    data: search_store::Store,
}

impl std::fmt::Debug for CatalogLineages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CatalogLineages")
    }
}

impl search_server::Lineages for CatalogLineages {
    fn of(&self, parent: &str) -> Arc<dyn search_es::seal::Lineage> {
        Arc::new(ParentStates { store: self.store.clone(), data: self.data.clone(), parent: parent.to_string() })
    }
}

struct ParentStates {
    store: Arc<Store>,
    data: search_store::Store,
    parent: String,
}

impl std::fmt::Debug for ParentStates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParentStates").field("parent", &self.parent).finish()
    }
}

#[async_trait::async_trait]
impl search_es::seal::Lineage for ParentStates {
    async fn sources(&self) -> Vec<Bytes> {
        let name = match self.store.get(&self.parent).await {
            Ok(Some(c)) => c.name,
            _ => match self.store.get_deleted(&self.parent).await {
                Ok(Some(d)) => d.stored_as,
                _ => return Vec::new(),
            },
        };
        // Either read failing gives nothing to compare with: everything not sealed as the
        // branch's own is then taken out, never kept as its own on half the evidence.
        match futures::future::join(self.data.read_cluster(&name), self.data.read_cluster_oldest(&name)).await {
            (Ok(now), Ok(oldest)) => [now, oldest].into_iter().flatten().map(|s| s.json).collect(),
            (now, oldest) => {
                tracing::warn!(parent = self.parent, error = ?now.err().or(oldest.err()), "reading a branch's parent's states failed: its secrets not sealed as its own are taken out");
                Vec::new()
            }
        }
    }
}

/// The key of a node without the deployment's (`<home>/key`), which seals clusters' passwords in
/// its own `search.db`: made once (48 random characters, mode 0600), then read back.
pub fn node_key(home: &std::path::Path) -> anyhow::Result<Arc<search_es::seal::Sealer>> {
    let path = home.join("key");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    match o.open(&path) {
        Ok(mut f) => {
            let key = random_string(48);
            std::io::Write::write_all(&mut f, key.as_bytes())?;
            f.sync_all()?;
            Ok(search_es::seal::Sealer::from_secret(&key).expect("48 characters"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(former_node_key(home)?.expect("it exists")),
        Err(e) => Err(anyhow::anyhow!("making search's key {}: {e}", path.display())),
    }
}

/// The node's own key ([`node_key`]) if it has one, never made: on a node given the deployment's
/// key since, it opens the passwords it sealed, for the store to seal them again.
fn former_node_key(home: &std::path::Path) -> anyhow::Result<Option<Arc<search_es::seal::Sealer>>> {
    let path = home.join("key");
    let key = match std::fs::read_to_string(&path) {
        Ok(k) => k,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::anyhow!("reading search's key {}: {e}", path.display())),
    };
    let sealer = search_es::seal::Sealer::from_secret(&key).ok_or_else(|| anyhow::anyhow!("search's key {} is too short (32 characters at least)", path.display()))?;
    Ok(Some(sealer))
}

pub(crate) fn random_string(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).expect("os randomness");
    bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
}

/// What came of [`Control::wake_for_jobs`].
pub(crate) enum Woken {
    Loaded,
    /// Another node has the cluster (it's moving), this one is stopping, or it's not to be woken:
    /// it stays due, for the node it's placed on at the next look.
    NotNow,
    Failed,
}

/// A store error as the API answers it: the store's refusals ([`search_store::Refused`]) are 409s.
/// One fenced by another node's claim (it moved) is too: a retry runs on the new owner.
fn refused_or_internal(e: anyhow::Error) -> ControlError {
    if let Some(r) = e.downcast_ref::<search_store::Refused>() {
        return ControlError::Conflict(r.0.clone());
    }
    if let Some(f) = e.downcast_ref::<search_store::Fenced>() {
        return ControlError::Conflict(format!("cluster {} moved to another node; retry", f.cluster));
    }
    ControlError::Internal(e)
}

/// The 409 for a write past a person's cap: the cap, their count, and how it's raised.
fn over(o: Over) -> ControlError {
    ControlError::Conflict(match o {
        Over::Clusters { cap, count } => format!(
            "you have {count} search clusters (branches included) and a person may have {cap}: delete one, or the operator can raise the cap with --search-max-clusters-per-person"
        ),
        Over::AlwaysOn { cap, count } => format!(
            "you have {count} always-on search clusters (idle_timeout_s 0) and a person may have {cap}: a cluster that sleeps when idle (idle_timeout_s above 0) doesn't count, or the operator can raise the cap with --search-max-always-on-per-person"
        ),
    })
}

pub fn new_id() -> String {
    format!("srch_{}", random_string(12))
}

pub fn now() -> i64 {
    now_ms() / 1000
}

/// Cluster names are DNS labels: they appear in host names (`<name>.<domain>`), Basic auth user
/// names and object keys. No `_` (Bearer tokens split at the last one) and no `@` or `:`.
/// What [`Control::reset_run`] puts a cluster back to.
#[derive(Clone, Copy)]
enum ResetTo<'a> {
    /// A copy of it made without `at`.
    Copy(&'a SearchCluster),
    /// How it was at a moment (Unix seconds), keeping an undo copy (`made_by`'s, within `caps`).
    At { at: i64, made_by: Option<&'a str>, caps: Caps },
}

/// The longest any node waits between saying its history settings are still its own
/// ([`Control::refresh_history_windows`]): what the fleet's freshness and a raise's lag are
/// counted from, whatever each node's `purge_interval`.
const HISTORY_REFRESH_MAX: Duration = Duration::from_secs(600);

/// How old a reset's mark must be before anything but the reset itself cleans what it left: a
/// reset still running elsewhere (a node that stalled past its lease) is long over by then.
const RESET_STALE_MS: i64 = 3_600_000;

/// The storage name of the point-in-time copy a reset to a moment of cluster `id` reads from:
/// derived from the id, so a reset's leftovers are found again; `_` keeps every cluster off it.
fn reset_copy(id: &str, started_ms: i64) -> String {
    format!("reset_{id}_{started_ms}")
}

/// The name of a reset's undo copy of cluster `name`: `<name>-undo-<5 random>`, the name cut
/// to fit 63 characters.
fn undo_name(name: &str) -> String {
    let suffix = format!("-undo-{}", random_string(5));
    let base = &name[..name.len().min(63 - suffix.len())];
    format!("{}{suffix}", base.trim_end_matches('-'))
}

pub fn valid_name(n: &str) -> bool {
    let b = n.as_bytes();
    (1..=63).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1] != b'-'
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub fn dialect(flavor: &str) -> Option<Dialect> {
    match flavor {
        "elasticsearch" => Some(Dialect::Elasticsearch),
        "opensearch" => Some(Dialect::OpenSearch),
        _ => None,
    }
}

/// What the node needs to serve a cluster.
pub fn spec_for(c: &SearchCluster) -> ClusterSpec {
    let mut spec = ClusterSpec::new(c.name.clone());
    spec.dialect = dialect(&c.flavor).unwrap_or(Dialect::Elasticsearch);
    spec.credentials = vec![Credential::password(c.password.clone())];
    spec.idle_unload = Some(if c.idle_timeout_s == 0 { ALWAYS_ON } else { Duration::from_secs(c.idle_timeout_s.max(1) as u64) });
    spec.max_in_flight = c.max_in_flight.max(1) as usize;
    spec.max_body_bytes = Some((c.max_body_mb.max(1) as usize) << 20);
    spec.destructive_requires_name = c.destructive_requires_name;
    spec.ip_allowlist = allowlist_of(&c.ip_allowlist);
    // The cluster's own, even empty (`[]`: no remote), never the node setting's.
    spec.reindex_whitelist = Some(c.reindex_whitelist.clone());
    spec.browser_per_minute = c.browser_per_minute.and_then(|n| u64::try_from(n).ok());
    spec.cors = c.cors.as_ref().and_then(|g| match search_server::cors::Cors::new(&g.allow_origin, g.allow_methods.as_deref(), g.allow_headers.as_deref(), g.max_age) {
        Ok(c) => Some(Arc::new(c)),
        // Checked when written; one that no longer parses (a hand-edited catalog) allows nobody.
        Err(e) => {
            tracing::error!(cluster = c.name, error = e, "a cluster's CORS settings in the catalog don't parse: CORS is off");
            None
        }
    });
    spec.catalog_id = Some(c.id.clone());
    spec.spend_capped = crate::spend::capped_reason(c);
    // What node-wide fairness and the crawler's site limits count by: its tenant.
    spec.owner = c.tenant();
    // Merge fairness's top level: the person it counts toward, so one person's projects share.
    spec.payer = c.counted_toward().map(str::to_string);
    // Only until its first load has marked what it inherited: a branch made before marking
    // existed, or one already marked, runs its jobs as its own.
    spec.branch_of = c.parent_id.clone().filter(|_| c.inherit_pending);
    // On every load: the parent's secrets in the branch's copy never open there.
    spec.parent = c.parent_id.clone();
    spec.history = c.history_s.map(|s| Duration::from_secs(s.max(0) as u64));
    spec
}

/// The node's allowlist for the catalog's rules. They were checked when written; one that no
/// longer parses (a hand-edited catalog) is logged and closes the list rather than opening it.
pub(crate) fn allowlist_of(rules: &[IpRule]) -> search_server::IpAllowlist {
    let mut nets = Vec::with_capacity(rules.len());
    for r in rules {
        match search_server::allow::parse_cidr(&r.cidr) {
            Ok(n) => nets.push(n),
            Err(e) => tracing::error!(cidr = r.cidr, error = e, "an IP allowlist entry in the catalog doesn't parse: it admits nobody"),
        }
    }
    if nets.is_empty() && !rules.is_empty() {
        // 0.0.0.0 is never a client's address.
        nets.push(std::net::IpAddr::from([0, 0, 0, 0]).into());
    }
    search_server::IpAllowlist::new(nets)
}

/// `target` as a loaded instance can take it now, and whether it needs a reload: the dialect
/// and the `destructive_requires_name` default are fixed when the engine opens the cluster.
/// Everything else (credentials, limits, permits) the node applies in place.
pub(crate) fn live_spec(mut target: ClusterSpec, l: &Loaded) -> (ClusterSpec, bool) {
    let reload = target.dialect != l.cluster.dialect || target.destructive_requires_name != l.cluster.config.destructive_requires_name;
    target.dialect = l.cluster.dialect;
    target.destructive_requires_name = l.cluster.config.destructive_requires_name;
    (target, reload)
}

/// Where clients reach cluster `name`: the front (`public_url`) when there is one, else this
/// node's listener; with a domain, the cluster's own host name under it.
fn connection_of(cfg: &SearchConfig, name: &str) -> Value {
    let front = cfg.public_url.as_deref().and_then(|u| reqwest::Url::parse(u).ok()).filter(|u| u.host_str().is_some());
    let (scheme, base_host, port) = match &front {
        Some(u) => (u.scheme(), u.host_str().unwrap_or_default().to_string(), u.port_or_known_default().unwrap_or(443)),
        None => (if cfg.tls { "https" } else { "http" }, cfg.public_host.clone(), cfg.http_port),
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port_part = if port == default_port { String::new() } else { format!(":{port}") };
    let host = match &cfg.domain {
        Some(d) => format!("{name}.{d}"),
        None => base_host,
    };
    json!({ "url": format!("{scheme}://{host}{port_part}"), "host": host, "port": port, "username": name })
}

/// What a link's credential may do (`None`): every index's data and the cluster's templates,
/// pipelines and lifecycle policies, as an app uses a cluster; no security (users, roles, keys).
/// Named indices (`Some`) get their data only: templates, pipelines and lifecycle policies are
/// the whole cluster's (a template for `tenant-a-*` could match `tenant-b-*`), so they go.
fn link_role(indices: Option<&[String]>) -> Value {
    match indices {
        // `post_behavioral_analytics_event`: an app that searches records its clicks
        // (`_application/analytics/{collection}/event/search_click`) with the same key.
        None => json!({
            "cluster": ["monitor", "manage_index_templates", "manage_ingest_pipelines", "manage_ilm", "post_behavioral_analytics_event"],
            "indices": [{ "names": ["*"], "privileges": ["all"] }]
        }),
        Some(names) => json!({ "cluster": ["monitor", "post_behavioral_analytics_event"], "indices": [{ "names": names, "privileges": ["all"] }] }),
    }
}

/// [`link_role`] in OpenSearch Security's terms (the opensearch dialect): the same action
/// groups and actions (ISM for ILM), no `restapi:` permission. Named indices keep the composite
/// and scroll actions, which OpenSearch checks as the cluster's (`_bulk`, `_mget`, `_msearch`).
fn os_link_role(indices: Option<&[String]>) -> Value {
    let mut cluster = vec!["cluster_monitor", "cluster_composite_ops", "indices:data/read/scroll*"];
    if indices.is_none() {
        cluster.extend(["cluster_manage_index_templates", "cluster_manage_pipelines", "cluster:admin/opendistro/ism/*"]);
    }
    let all = ["*".to_string()];
    json!({
        "description": if indices.is_none() { "roll: an app's link (data, templates, pipelines, ISM; no security)" } else { "roll: a key's data on its indices" },
        "cluster_permissions": cluster,
        "index_permissions": [{ "index_patterns": indices.unwrap_or(&all[..]), "allowed_actions": ["indices_all"] }]
    })
}

/// What an API key from the keys route may do ([`Control::create_key`]'s `access`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAccess {
    /// Everything the cluster's own user may do (whole-cluster: no `indices`).
    Admin,
    /// [`link_role`]: every index's data plus templates, pipelines and lifecycle policies, or
    /// with named `indices` their data only.
    Data,
    /// `read` and `view_index_metadata` on `indices`, no cluster privilege: a frontend's key.
    Read,
    /// `create_doc` and `auto_configure` on exactly the named `indices` (data streams), no
    /// cluster privilege: an append-only log drain, which can't read what it wrote.
    Append,
    /// `create_doc` and `auto_configure` on OpenTelemetry's own data streams ([`OTEL_STREAMS`])
    /// and nothing else: an OpenTelemetry Collector or SDK writing through the OTLP intake
    /// (`POST /_otlp/v1/logs`), whose dataset routing an exact-name `append` key can't follow.
    Otel,
}

/// The data streams an `otel` key reaches: what the OTLP intake writes, under the built-in
/// `logs-otel@template` family.
pub const OTEL_STREAMS: [&str; 3] = ["logs-*.otel-*", "traces-*.otel-*", "metrics-*.otel-*"];

impl KeyAccess {
    pub fn parse(s: &str) -> Result<KeyAccess> {
        Ok(match s {
            "admin" => KeyAccess::Admin,
            "data" => KeyAccess::Data,
            "read" => KeyAccess::Read,
            "append" => KeyAccess::Append,
            "otel" => KeyAccess::Otel,
            a => return Err(ControlError::Invalid(format!("access must be admin, data, read, append or otel, not {a:?}"))),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            KeyAccess::Admin => "admin",
            KeyAccess::Data => "data",
            KeyAccess::Read => "read",
            KeyAccess::Append => "append",
            KeyAccess::Otel => "otel",
        }
    }

    /// The key's role descriptor on an Elasticsearch-flavor cluster (`None`: the owner's own).
    /// `named`: the caller gave `indices` (else they're the default, every index).
    fn es_role(self, indices: &[String], named: bool) -> Option<Value> {
        match self {
            KeyAccess::Admin => None,
            KeyAccess::Data => Some(link_role(named.then_some(indices))),
            KeyAccess::Read => Some(json!({ "cluster": [], "indices": [{ "names": indices, "privileges": ["read", "view_index_metadata"] }] })),
            KeyAccess::Append | KeyAccess::Otel => Some(json!({ "cluster": [], "indices": [{ "names": indices, "privileges": ["create_doc", "auto_configure"] }] })),
        }
    }

    /// The key user's role on an OpenSearch-flavor cluster (`None`: `all_access`). `read` holds
    /// `cluster_composite_ops_ro` too: OpenSearch checks `_msearch`, `_mget` and scrolls as
    /// cluster actions. `append` has no OpenSearch equivalent (its index action also overwrites).
    fn os_role(self, indices: &[String], named: bool) -> Result<Option<Value>> {
        Ok(match self {
            KeyAccess::Admin => None,
            KeyAccess::Data => Some(os_link_role(named.then_some(indices))),
            KeyAccess::Read => Some(json!({
                "description": "roll: a read-only key",
                "cluster_permissions": ["cluster_composite_ops_ro"],
                "index_permissions": [{ "index_patterns": indices, "allowed_actions": ["read", "indices:admin/get", "indices:admin/mappings/get*"] }]
            })),
            KeyAccess::Append | KeyAccess::Otel => {
                return Err(ControlError::Invalid(format!(
                    "{} keys need Elasticsearch's create_doc privilege, which an OpenSearch-flavor cluster doesn't have: use data with indices",
                    self.as_str()
                )));
            }
        })
    }
}

/// Most index patterns one key may name.
const MAX_KEY_INDICES: usize = 100;

/// A key's `indices` (default every index, `["*"]`): Elasticsearch index names or wildcards of
/// them, never a remote cluster's (`alias:…`), a hidden or system index (`.…`), an exclusion
/// (`-…`) or `_all`. `concrete`: names only, no wildcards (`append`).
fn key_indices(indices: Option<Vec<String>>, concrete: bool) -> Result<Vec<String>> {
    let Some(list) = indices else {
        if concrete {
            return Err(ControlError::Invalid("an append key names its indices (data streams): indices".into()));
        }
        return Ok(vec!["*".into()]);
    };
    if list.is_empty() || list.len() > MAX_KEY_INDICES {
        return Err(ControlError::Invalid(format!("indices: 1 to {MAX_KEY_INDICES} index names or patterns")));
    }
    for i in &list {
        let bad = |why: &str| ControlError::Invalid(format!("indices: [{i}] {why}"));
        if i.is_empty() || i.len() > 255 {
            return Err(bad("must be 1 to 255 bytes"));
        }
        if i.contains(':') {
            return Err(bad("names a remote cluster's indices, which a key of this cluster can't"));
        }
        if i.starts_with(['.', '-', '_', '+']) {
            return Err(bad("must not start with '.', '-', '_' or '+'"));
        }
        if i.chars().any(|c| c.is_uppercase() || matches!(c, '\\' | '/' | '"' | '<' | '>' | '|' | ' ' | ',' | '#')) {
            return Err(bad("isn't an index name or pattern (lowercase, no \\ / \" < > | , # or spaces)"));
        }
        if concrete && i.contains(['*', '?']) {
            return Err(bad("is a pattern: an append key names its data streams exactly"));
        }
    }
    Ok(list)
}

/// The name prefix of the internal users the keys route makes on OpenSearch-flavor clusters.
const OS_KEY_PREFIX: &str = search_es::xpack::security::opensearch::KEY_USER_PREFIXES[0];
/// The name prefix of the internal users links make on OpenSearch-flavor clusters.
const OS_LINK_PREFIX: &str = search_es::xpack::security::opensearch::KEY_USER_PREFIXES[1];

/// A link's credential ([`Control::mint_link`]): its variables (unprefixed) and what revoking
/// it takes.
#[derive(Clone)]
pub struct LinkCredential {
    pub vars: Vec<(String, String)>,
    pub kept: String,
}

impl std::fmt::Debug for LinkCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let vars: Vec<_> = self.vars.iter().map(|(k, _)| (k.as_str(), "<redacted>")).collect();
        f.debug_struct("LinkCredential").field("vars", &vars).field("kept", &self.kept).finish()
    }
}

/// `spec` with a secret nobody knows.
fn locked_spec(spec: &ClusterSpec) -> ClusterSpec {
    let mut s = spec.clone();
    s.credentials = vec![Credential::password(random_string(48))];
    s
}

#[derive(Serialize)]
pub struct Usage {
    pub cluster_id: String,
    pub days: i64,
    /// Hours of the window the cluster existed (what always-on services would bill).
    pub hours: f64,
    #[serde(flatten)]
    pub totals: UsageTotals,
    pub stored_bytes: i64,
    pub cost: Cost,
    /// This UTC month's cost so far (what its spend cap, `crate::spend`, is held to).
    pub month_usd: f64,
}

/// A metrics range: which ring it reads (`res`), the step of its points and how many.
struct MetricsRange {
    res: i64,
    step: i64,
    points: i64,
}

impl MetricsRange {
    fn parse(range: &str) -> Option<MetricsRange> {
        match range {
            // A minute a point.
            "1h" => Some(MetricsRange { res: 60, step: 60, points: 60 }),
            // 15 minutes a point, from the minute ring.
            "24h" => Some(MetricsRange { res: 60, step: 900, points: 96 }),
            // 2 hours a point, from the hour ring.
            "14d" => Some(MetricsRange { res: 3600, step: 7200, points: 168 }),
            _ => None,
        }
    }
}

/// One kind's (or every kind's) requests over `seconds`, as the metrics route answers them.
fn summary_json(k: &search_server::metrics::KindStats, seconds: i64) -> Value {
    let ms = |q: f64| k.latency.quantile(q).map(|us| (us / 1000.0 * 1000.0).round() / 1000.0);
    json!({
        "requests": k.requests(),
        "rate": k.requests() as f64 / seconds.max(1) as f64,
        "2xx": k.ok,
        "4xx": k.client_errors,
        "5xx": k.server_errors,
        "rejected": k.rejected,
        "p50_ms": ms(0.5),
        "p95_ms": ms(0.95),
        "p99_ms": ms(0.99),
    })
}

fn point_json(at: i64, s: &search_server::metrics::Stats, seconds: i64) -> Value {
    let mut v = json!({ "at": at, "all": summary_json(&s.all(), seconds) });
    for k in search_server::metrics::KINDS {
        v[k.name()] = summary_json(s.kind(k), seconds);
    }
    v
}

/// What runs on a cluster ([`Control::operation`]): a delete or a reset alone, branches of it
/// side by side.
enum Ops {
    Alone,
    Branches(usize),
}

/// An operation running on a cluster ([`Control::operation`]); ends when dropped.
pub(crate) struct Operation<'a> {
    control: &'a Control,
    id: String,
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        let mut ops = self.control.operations.lock();
        if let Some(Ops::Branches(n)) = ops.get_mut(&self.id)
            && *n > 1
        {
            *n -= 1;
            return;
        }
        ops.remove(&self.id);
    }
}

/// A cluster locked out of waking for a delete or a reset ([`Control::lock_out`]). Released
/// however the operation ends, when it returns, fails or panics: a lock-out left counted would
/// keep the cluster (and a later one of its name) from ever waking on this node. A catalog row
/// hidden from other nodes for it is shown again unless the operation ends it ([`LockOut::end`]).
pub(crate) struct LockOut {
    control: Arc<Control>,
    name: String,
    /// The catalog row a delete has claimed (on a fleet it's hidden from lookups), by id, and the
    /// claim.
    hidden: Option<(String, String)>,
    ended: bool,
}

impl LockOut {
    /// The operation's own end (under `specs`): the lock-out goes, and the caller decides about
    /// the hidden row and the spec.
    fn end(mut self) {
        self.ended = true;
        self.control.wakes.set_deleting(&self.name, false);
    }
}

impl Drop for LockOut {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        self.control.wakes.set_deleting(&self.name, false);
        let (c, name, hidden) = (self.control.clone(), self.name.clone(), self.hidden.take());
        tokio::spawn(async move {
            if let Some((id, claim)) = hidden {
                c.show(&id, &claim, &name, false).await;
            }
            let _g = c.specs.lock().await;
            c.apply_spec(&name).await;
        });
    }
}

pub struct Control {
    pub cfg: SearchConfig,
    pub store: Arc<Store>,
    pub node: Arc<Node>,
    /// Segments, WAL and cluster metadata on object storage.
    pub data: search_store::Store,
    pub meter: Arc<Meter>,
    /// Wakes in progress and clusters being deleted ([`crate::wake`]).
    pub(crate) wakes: Arc<Wakes>,
    /// One query suggestions build at a time per index (`crate::suggestions`), by cluster id and
    /// index.
    pub(crate) suggest_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Serializes changes of a cluster's description with applying it to the node, so the node
    /// never ends up with an older one than the catalog's.
    specs: tokio::sync::Mutex<()>,
    /// Held across a password change, a store into roll secrets included (read, check, rotate,
    /// write, re-read), so one can't land inside another and leave a secret holding a dead
    /// password. Rare, so one for the node.
    passwords: tokio::sync::Mutex<()>,
    /// Loaded clusters whose new settings need a reload (dialect, the
    /// `destructive_requires_name` default): unloaded once no request runs.
    reloads: Mutex<HashSet<String>>,
    /// Clusters (by catalog id) a delete or a reset is running on: one at a time ([`Operation`]).
    operations: Mutex<HashMap<String, Ops>>,
    reloader: AtomicBool,
    /// This node's reseal heartbeat, held until it shuts down (`crate::reseal`).
    reseal_beat: Mutex<Option<roll_keyring::reseal::Heartbeat>>,
    /// One reseal of a cluster's state at a time, by catalog id (`crate::reseal`): its load's and
    /// the pass's never both walk it.
    pub(crate) reseals: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(crate) me: OnceLock<Weak<Control>>,
    /// Health alerts' chat way out, HTTP client and worker flag (`crate::alerts`).
    pub(crate) alerts: crate::alerts::Alerts,
    /// Exports' HTTP client and worker flag (`crate::exports`).
    pub(crate) exports: crate::exports::Exports,
    /// When each loaded cluster's figures were last read from storage (ms), by catalog id.
    refreshed: Mutex<HashMap<String, i64>>,
    /// The default window and maximum this node keeps by (seconds): its configuration's, raised
    /// to what the fleet's catalog recorded ([`Control::refresh_history_windows`]).
    history_windows: Mutex<(i64, i64)>,
    /// The roll-cluster fleet this node serves clusters in ([`Control::join`]).
    leases: OnceLock<Arc<crate::cluster::ClusterLeases>>,
    /// Whose the names are that requests come with, there.
    pub(crate) names: Arc<crate::cluster::Names>,
    /// Resolves snapshot repositories' credential references ([`Control::set_secrets`]).
    secret_refs: Arc<crate::secret_refs::CatalogRefs>,
    /// roll streams, for `roll_stream` connectors ([`Control::set_streams`]).
    pub(crate) streams: Arc<crate::streams::Hub>,
    pub(crate) postgres: Arc<crate::roll_postgres::Hub>,
    /// Told of the branches people make ([`Control::on_branch`]).
    on_branch: OnceLock<OnBranch>,
    /// The workspace project a cluster is at home in ([`Control::set_home_of`]).
    home_of: OnceLock<HomeOf>,
    /// Told of each cluster purged for good ([`Control::on_purged`]).
    on_purged: OnceLock<OnPurged>,
    /// Told of each cluster that came back to life ([`Control::on_revived`]).
    on_revived: OnceLock<OnPurged>,
    /// Whether a remote link's maker may still administer its target ([`Control::set_link_makers`]).
    pub(crate) link_makers: OnceLock<crate::remotes::LinkMakers>,
}

/// Called with a purged cluster's id, once it's gone for good.
pub type OnPurged = Box<dyn Fn(&str) + Send + Sync>;

/// Called with a new branch's parent and the branch, once it's in the catalog; an error (why)
/// undoes the branch ([`Control::branched`]).
pub type OnBranch = Box<dyn Fn(&SearchCluster, &SearchCluster) -> std::result::Result<(), String> + Send + Sync>;

/// The workspace project cluster `id` is at home in, if any; an error (why) when that can't be read.
pub type HomeOf = Box<dyn Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync>;

impl Control {
    pub async fn new(cfg: SearchConfig, objects: Objects) -> anyhow::Result<Arc<Self>> {
        Self::open(cfg, objects, None).await
    }

    /// [`Control::new`] with the WAL in its own object store (S3 Express One Zone).
    pub async fn open(cfg: SearchConfig, objects: Objects, wal_objects: Option<Objects>) -> anyhow::Result<Arc<Self>> {
        Self::open_with(cfg, objects, wal_objects, None).await
    }

    /// [`Control::new`] on a catalog the caller made (nodes of a fleet in one process share one).
    pub async fn with_catalog(cfg: SearchConfig, objects: Objects, catalog: Arc<Store>) -> anyhow::Result<Arc<Self>> {
        Self::open_with(cfg, objects, None, Some(catalog)).await
    }

    async fn open_with(cfg: SearchConfig, objects: Objects, wal_objects: Option<Objects>, catalog: Option<Arc<Store>>) -> anyhow::Result<Arc<Self>> {
        search_es::search::check_max_time(&cfg.node_settings)?;
        anyhow::ensure!(cfg.reseal_wakes_per_minute > 0, "search's reseal wakes per minute must be at least 1");
        std::fs::create_dir_all(&cfg.home)?;
        let store = match (catalog, &cfg.catalog) {
            (Some(c), _) => c,
            (None, Some(url)) => {
                // Every node opens every cluster's password: a key of one node's own can't.
                let Some(sealer) = cfg.sealer.clone() else {
                    anyhow::bail!("search on a fleet needs ROLL_SECRET_KEY: clusters' passwords in the shared catalog are sealed with it");
                };
                Arc::new(Store::postgres(url, code_sql::PgOptions { max_connections: cfg.catalog_connections.max(1), ca: cfg.catalog_ca.clone(), ..Default::default() }, sealer)?)
            }
            (None, None) => {
                let (sealer, former) = match &cfg.sealer {
                    Some(s) => (s.clone(), former_node_key(&cfg.home)?),
                    None => (node_key(&cfg.home)?, None),
                };
                Arc::new(Store::open(&cfg.home.join("search.db"), sealer, former)?)
            }
        };
        // Remotes kept in the clear by an older node, or under the node's own key before it had the
        // deployment's: sealed with the store's key now.
        let n = store.seal_remote_credentials().await?;
        if n > 0 {
            tracing::info!(remotes = n, "sealed remote credentials with the store's key");
        }
        let scfg = StoreConfig {
            node: cfg.node_name.clone(),
            wal: WalConfig { sync_objects: cfg.sync_objects, ..WalConfig::default() },
            cache_bytes: cfg.cache_bytes,
            manifest_retain_ms: cfg.history_retention.as_millis() as u64,
            history_max_ms: cfg.history_max.max(cfg.history_retention).as_millis() as u64,
            // Segments fetched from object storage are checked whole before the cache keeps them.
            verify: Some(search_server::persist::segment_verifier()),
            ..StoreConfig::default()
        };
        let data = match wal_objects {
            Some(w) => search_store::Store::open_with_wal_objects(objects, w, cfg.home.join("cache"), scfg).await?,
            None => search_store::Store::open(objects, cfg.home.join("cache"), scfg).await?,
        };
        let meter = Meter::new(store.clone());
        let wakes = Arc::new(Wakes::default());
        let hooks = Arc::new(ControlHooks { meter: MeterHooks(meter.clone()), wakes: wakes.clone(), control: OnceLock::new() });
        let secret_refs = Arc::new(crate::secret_refs::CatalogRefs { store: store.clone(), secrets: OnceLock::new() });
        let streams = Arc::new(crate::streams::Hub::default());
        let postgres = Arc::new(crate::roll_postgres::Hub::default());
        let links = Arc::new(crate::remotes::ControlLinks::new(cfg.domain.clone()));
        let grants = Arc::new(crate::follows::ControlGrants::default());
        let node = Node::with_hooks(
            Arc::new(SqlCatalog { store: store.clone(), wakes: wakes.clone() }),
            Arc::new(GuardedStores { inner: ObjectStores::new(data.clone()), store: store.clone(), wakes: wakes.clone() }),
            NodeConfig {
                node_name: cfg.node_name.clone(),
                domain: cfg.domain.clone(),
                idle_unload: Some(cfg.idle_unload),
                test_features: cfg.test_features,
                node_settings: cfg.node_settings.clone(),
                memory_budget: cfg.memory_budget,
                max_in_flight_bytes: cfg.max_in_flight_bytes,
                sealer: cfg.sealer.clone(),
                unsealed_secrets: cfg.unsealed_secrets,
                max_analysis_bytes: cfg.max_analysis_bytes,
                default_repository: cfg.default_repository.clone(),
                links: Some(links.clone()),
                follow_grants: Some(grants.clone()),
                follow: cfg.follow,
                sites: Some(Arc::new(crate::sites::CatalogSites { store: store.clone() })),
                audit: cfg.audit.clone(),
                embedder: cfg.embed.clone().map(search_server::embed::EmbedPool::new),
                secret_refs: Some(search_es::secret_refs::Resolver(secret_refs.clone())),
                streams: Some(search_es::xpack::entsearch::sync::stream::Streams(streams.clone())),
                roll_postgres: Some(search_es::xpack::entsearch::sync::roll_postgres::Postgres(postgres.clone())),
                lineages: Some(Arc::new(CatalogLineages { store: store.clone(), data: data.clone() })),
                ..NodeConfig::default()
            },
            hooks.clone(),
        );
        let alerts = crate::alerts::Alerts::new(cfg.alerts_allow_private);
        let exports = crate::exports::Exports::new(cfg.exports_allow_private);
        let history_windows = (cfg.history_retention.as_secs() as i64, cfg.history_max.max(cfg.history_retention).as_secs() as i64);
        // Every node, rotating or not, says which key it seals with (`crate::reseal`); first, the
        // cluster records a node on another key superseded go, before this node's first heartbeat
        // prunes heartbeats a day old.
        if let Some(s) = &cfg.sealer
            && let Err(e) = crate::reseal::forget_superseded(&store, &s.key_id())
        {
            tracing::warn!(error = %e, "dropping search clusters' superseded reseal records failed");
        }
        let reseal_beat = Mutex::new(Some(crate::reseal::start_heartbeat(&store)));
        let control = Arc::new(Self {
            cfg,
            store,
            node,
            data,
            meter,
            wakes,
            suggest_locks: Mutex::new(HashMap::new()),
            specs: tokio::sync::Mutex::new(()),
            passwords: tokio::sync::Mutex::new(()),
            reloads: Mutex::new(HashSet::new()),
            operations: Mutex::new(HashMap::new()),
            reloader: AtomicBool::new(false),
            reseal_beat,
            reseals: Mutex::new(HashMap::new()),
            me: OnceLock::new(),
            alerts,
            exports,
            refreshed: Mutex::new(HashMap::new()),
            history_windows: Mutex::new(history_windows),
            leases: OnceLock::new(),
            names: Default::default(),
            secret_refs,
            streams,
            postgres,
            on_branch: OnceLock::new(),
            home_of: OnceLock::new(),
            on_purged: OnceLock::new(),
            on_revived: OnceLock::new(),
            link_makers: OnceLock::new(),
        });
        // Nothing can load before the node is handed out, so the hook always finds the control.
        let _ = hooks.control.set(Arc::downgrade(&control));
        links.set(Arc::downgrade(&control));
        grants.set(Arc::downgrade(&control));
        control.data.on_change(Box::new(move |cluster, index| grants.changed(cluster, index)));
        let _ = control.me.set(Arc::downgrade(&control));
        // A node window or maximum raised since the catalog last saw them: clusters whose window
        // grows keep history only from now less the window they had (plus, on a fleet, the time
        // other nodes take to read the new one and keep by it too).
        let (default, max) = (control.cfg.history_retention.as_secs() as i64, control.cfg.history_max.max(control.cfg.history_retention).as_secs() as i64);
        // On a fleet, a refresh period (other nodes adopt the new window by then) and a minute
        // of clock skew between nodes.
        let lag = if control.cfg.catalog.is_some() { HISTORY_REFRESH_MAX.as_secs() as i64 + 60 } else { 0 };
        let now_s = (now_ms() + 999).div_euclid(1000);
        match control.store.widen_history(&control.cfg.node_name, default, max, now_s, lag, control.history_fresh_s()).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(clusters = n, "search history windows grew; each keeps history from now on"),
            Err(e) => tracing::warn!(error = %e, "recording the node's history windows failed"),
        }
        control.refresh_history_windows().await;
        control.start_metering();
        control.start_gc();
        control.start_purges();
        control.start_history_refresh();
        control.start_always_on();
        control.start_job_wakes();
        control.start_site_rechecks();
        control.start_reseal();
        Ok(control)
    }

    /// Take part in a roll-cluster fleet (docs/search/architecture.md, "On the fleet"):
    /// clusters are served by the holders of their leases from now on. Call once, before
    /// serving; the control must have been opened with `sync_objects` (another node replays
    /// this one's WAL after a takeover, so a write is acknowledged once it is in object storage).
    pub fn join(self: &Arc<Self>, cluster: Arc<roll_cluster::Cluster>) -> anyhow::Result<()> {
        anyhow::ensure!(self.cfg.sync_objects, "search on a fleet needs sync_objects: acknowledged writes must be in object storage");
        let leases = crate::cluster::ClusterLeases::new(cluster.clone());
        let node = Arc::downgrade(&self.node);
        leases.on_ending(Arc::new(move |name: String, how: crate::cluster::Move| {
            let node = node.clone();
            Box::pin(async move {
                let Some(n) = node.upgrade() else { return true };
                match how {
                    crate::cluster::Move::InOrder => n.hand_over(&name).await,
                    crate::cluster::Move::End => {
                        n.end_requests(&name);
                        false
                    }
                    crate::cluster::Move::Now => n.hand_over_now(&name).await,
                }
            })
        }));
        if self.leases.set(leases.clone()).is_err() {
            return Ok(());
        }
        self.node.set_leases(leases);
        tokio::spawn(crate::cluster::release_idle(Arc::downgrade(self)));
        tracing::info!(node = cluster.node_id(), backend = cluster.backend_name(), "roll search: clusters are served by their owners");
        Ok(())
    }

    /// On a fleet, records in the catalog that `name` is loaded here (or no longer is), so lists
    /// show where without reading leases. Best effort: a failure only makes lists less exact.
    pub(crate) async fn note_loaded(&self, name: &str, loaded: bool) {
        let Some(l) = self.cluster_leases() else { return };
        let me = l.cluster().node_id();
        if let Err(e) = self.store.set_loaded_on(name, loaded.then_some(me), me).await {
            tracing::debug!(cluster = name, error = %e, "recording where a search cluster is loaded failed");
        }
    }

    /// Records when a sleeping cluster must wake for its next background job ([`Self::start_job_wakes`]).
    pub(crate) async fn note_wake_at(&self, name: &str, at: Option<i64>) {
        if let Err(e) = self.store.set_wake_at(name, at).await {
            tracing::warn!(cluster = name, error = %e, "recording a search cluster's next job failed");
        }
    }

    /// Wakes sleeping clusters whose background jobs (a started transform's trigger, an ISM
    /// job) came due, as Elasticsearch runs them on schedule: every `job_wake_interval`, the
    /// clusters the catalog says are due load (on a fleet, on the node their lease is placed
    /// on), run what is due, and sleep again after their idle timeout, billed as loaded time.
    /// Unloading records the next due time; a cluster with no jobs is never woken.
    fn start_job_wakes(&self) {
        let (Some(me), Some(every)) = (self.me.get().cloned(), self.cfg.job_wake_interval) else { return };
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(c) = me.upgrade() else { return };
                match c.store.due_wakes(crate::meter::now_ms()).await {
                    Ok(due) => {
                        for cluster in &due {
                            c.wake_for_jobs(cluster).await;
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "listing search clusters with due jobs failed"),
                }
                c.wake_for_suggestions().await;
                c.wake_for_streams().await;
                c.sweep_postgres_lag().await;
            }
        });
    }

    /// Wakes sleeping cluster `c` here, if this node is the one to (billed as loaded time, as any
    /// load is).
    pub(crate) async fn wake_for_jobs(&self, c: &SearchCluster) -> Woken {
        // At its spend cap its jobs wait (still due) until the cap lifts.
        if !self.may_wake(c) {
            return Woken::NotNow;
        }
        let Err(e) = self.node.open(spec_for(c)).await else { return Woken::Loaded };
        tracing::info!(cluster = c.name, error = %e, "waking a search cluster for its due jobs failed");
        if e.is::<OpenError>() {
            return Woken::NotNow;
        }
        // Tried again a minute on, not every pass.
        self.note_wake_at(&c.name, Some(crate::meter::now_ms() + 60_000)).await;
        Woken::Failed
    }

    /// Whether sleeping cluster `c` is this node's to wake now: not at its spend cap, not loaded
    /// or being deleted, and (on a fleet) placed here.
    pub(crate) fn may_wake(&self, c: &SearchCluster) -> bool {
        c.spend_capped_at.is_none() && self.node.get_loaded(&c.name).is_none() && !self.wakes.is_deleting(&c.name) && self.wakes_here(&c.name)
    }

    /// Whether this node is the one to wake sleeping cluster `name` for its background work:
    /// always on a single node; on a fleet, the node its lease is placed on.
    pub(crate) fn wakes_here(&self, name: &str) -> bool {
        self.cluster_leases().is_none_or(|l| l.cluster().preferred(&crate::cluster::key(name)).is_some_and(|n| n.id == l.cluster().node_id()))
    }

    /// The fleet's leases, when this node is in one ([`Control::join`]).
    /// Lets snapshot repositories name roll secrets references (`roll://ENV/KEY`) as
    /// credentials, resolved by `secrets` ([`crate::secret_refs`]). Once; until then (and
    /// without it) references are refused.
    pub fn set_secrets(&self, secrets: Arc<dyn crate::secret_refs::ResourceSecrets>) {
        let _ = self.secret_refs.secrets.set(secrets);
    }

    /// Tell `f` of the branches people make, with their parents ([`Control::branched`]; rolld: a
    /// branch stays in the workspace project its parent is at home in, so the members who could
    /// branch it reach the copy). Once.
    pub fn on_branch(&self, f: OnBranch) {
        let _ = self.on_branch.set(f);
    }

    /// Where clusters are at home in the workspace (rolld), for a branch's project
    /// ([`Control::home_of`]). Once.
    pub fn set_home_of(&self, f: HomeOf) {
        let _ = self.home_of.set(f);
    }

    /// The workspace project cluster `id` is at home in (none without a workspace); 503 when
    /// that can't be read.
    pub fn home_of(&self, id: &str) -> Result<Option<String>> {
        match self.home_of.get() {
            Some(f) => f(id).map_err(|e| ControlError::Unavailable(format!("can't tell which project search cluster {id} is in ({e}): try again"))),
            None => Ok(None),
        }
    }

    /// Tell `f` of each cluster purged for good (rolld: its home and canvas places go, so nothing
    /// keeps a project's trust in it). A delete kept for restoring isn't a purge. Once.
    pub fn on_purged(&self, f: OnPurged) {
        let _ = self.on_purged.set(f);
    }

    /// Tell `f` of each cluster that's live again after something else could see it gone: a
    /// delete that failed (un-hidden) or a restore, once it's committed (rolld: a project deleted
    /// meanwhile keeps no home for it). Once.
    pub fn on_revived(&self, f: OnPurged) {
        let _ = self.on_revived.set(f);
    }

    fn revived(&self, id: &str) {
        if let Some(f) = self.on_revived.get() {
            f(id);
        }
    }

    /// A person made `branch` of `parent` through the API ([`Control::on_branch`]). The
    /// operator's own branches (previews' data copies) aren't told: they belong to no project.
    /// A branch the hook can't put in its parent's project is deleted again (503): a copy of a
    /// project's data is never left anywhere else, nor its maker's.
    pub async fn branched(&self, parent: &SearchCluster, branch: &SearchCluster) -> Result<()> {
        let Some(f) = self.on_branch.get() else { return Ok(()) };
        let Err(why) = f(parent, branch) else { return Ok(()) };
        if let Err(e) = self.delete(&branch.id).await {
            tracing::warn!(branch = branch.name, error = %e, "deleting a search branch that couldn't be put in its parent's project failed");
        }
        Err(ControlError::Unavailable(format!("branch {} of {} couldn't be put in its parent's project, so it wasn't made ({why}): try again", branch.name, parent.name)))
    }

    pub fn cluster_leases(&self) -> Option<&Arc<crate::cluster::ClusterLeases>> {
        self.leases.get()
    }

    pub fn objects(&self) -> &Objects {
        self.data.objects()
    }

    /// Stops the node for good (SIGTERM): unloads every cluster (flushing it and handing its
    /// lease back, so another node takes over at once), accounts usage and makes the WAL
    /// durable. On a fleet, rolld's drain has handed the clusters over before this runs.
    pub async fn shutdown(&self) -> anyhow::Result<()> {
        self.shutdown_within(Duration::from_secs(60)).await
    }

    pub async fn shutdown_within(&self, timeout: Duration) -> anyhow::Result<()> {
        let r = self.node.shutdown(timeout).await;
        // Unloaded everything and loads nothing more: it seals nothing from now on.
        self.reseal_beat.lock().take();
        if let Err(e) = self.sample().await {
            tracing::warn!(error = %e, "search metering failed");
        }
        r
    }

    // --- clusters -------------------------------------------------------------------------

    /// The id (`srch_…`) of the cluster `id_or_name` names, if it exists: one indexed catalog
    /// read, for resolvers that key rules by id (roll's access catalogue).
    pub async fn resolve_id(&self, id_or_name: &str) -> Option<String> {
        self.get(id_or_name).await.ok().map(|c| c.id)
    }

    pub async fn get(&self, id_or_name: &str) -> Result<SearchCluster> {
        if let Some(c) = self.store.get(id_or_name).await? {
            return Ok(c);
        }
        self.store.by_name(id_or_name).await?.ok_or_else(|| ControlError::NotFound(format!("no search cluster {id_or_name}")))
    }

    pub async fn list(&self) -> Result<Vec<SearchCluster>> {
        Ok(self.store.list().await?)
    }

    fn check(&self, c: &SearchCluster) -> Result<()> {
        if !valid_name(&c.name) {
            return Err(ControlError::Invalid("name: 1-63 lowercase letters, digits or '-', starting with a letter and not ending with '-'".into()));
        }
        if dialect(&c.flavor).is_none() {
            return Err(ControlError::Invalid(format!("unknown flavor {}: use elasticsearch or opensearch", c.flavor)));
        }
        if c.idle_timeout_s < 0 {
            return Err(ControlError::Invalid("idle_timeout_s can't be negative".into()));
        }
        if !(1..=4096).contains(&c.max_in_flight) {
            return Err(ControlError::Invalid("max_in_flight must be between 1 and 4096".into()));
        }
        // Elasticsearch caps http.max_content_length at 2 GB (Integer.MAX_VALUE bytes).
        if !(1..=2047).contains(&c.max_body_mb) {
            return Err(ControlError::Invalid("max_body_mb must be between 1 and 2047".into()));
        }
        Ok(())
    }

    /// A `history_s` a request sets: 0 to the node's maximum. Checked only when given, so a
    /// maximum lowered since a cluster set its window doesn't refuse its other changes (its
    /// window is capped anyway: [`Control::window_s`]).
    fn check_history(&self, o: &ClusterOptions) -> Result<()> {
        let max = self.history_max_s();
        if let Some(Some(h)) = o.history_s
            && !(0..=max).contains(&h)
        {
            return Err(ControlError::Invalid(format!("history_s must be between 0 and {max} (this node's maximum)")));
        }
        Ok(())
    }

    /// The longest point-in-time window a cluster may have, seconds.
    pub fn history_max_s(&self) -> i64 {
        self.history_windows.lock().1
    }

    /// `c`'s point-in-time window, seconds: its own, else the node's default, at most the node's
    /// maximum (lowered since it was set).
    pub fn window_s(&self, c: &SearchCluster) -> i64 {
        self.window_of(c.history_s)
    }

    /// The window of a cluster whose own is `own` (`None`: the node's default), seconds.
    fn window_of(&self, own: Option<i64>) -> i64 {
        let (default, max) = *self.history_windows.lock();
        own.unwrap_or(default).clamp(0, max)
    }

    /// Says this node's history settings are still its own and keeps at least the largest of
    /// every node's from now on ([`Store::fleet_history`]), here and in the store: a node still on
    /// a shorter configuration never prunes history another node's settings promised. On every
    /// start, before garbage collection and every purge pass.
    async fn refresh_history_windows(&self) {
        let own = (self.cfg.history_retention.as_secs() as i64, self.cfg.history_max.max(self.cfg.history_retention).as_secs() as i64);
        let now = now();
        let (default, max) = match self.store.fleet_history(&self.cfg.node_name, own.0, own.1, now, now - self.history_fresh_s()).await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "reading the fleet's history settings failed");
                return;
            }
        };
        let max = max.max(default);
        *self.history_windows.lock() = (default, max);
        self.data.set_node_windows(default as u64 * 1000, max as u64 * 1000);
    }

    /// How often a node says its history settings are still its own ([`Control::refresh_history_windows`]
    /// runs with every purge pass).
    /// At most [`HISTORY_REFRESH_MAX`], whatever `purge_interval` says (sooner where it's shorter),
    /// so the fleet-wide bounds below hold on every node alike.
    fn history_refresh(&self) -> Duration {
        self.cfg.purge_interval.unwrap_or(HISTORY_REFRESH_MAX).min(HISTORY_REFRESH_MAX)
    }

    /// How long a node's recorded settings count after it last said so: the same on every node
    /// (three of the longest refresh), so no two nodes disagree on who's still in the fleet.
    fn history_fresh_s(&self) -> i64 {
        HISTORY_REFRESH_MAX.as_secs() as i64 * 3
    }

    /// Refuses a moment (`at_ms`) before what `c`'s store still keeps: its oldest retained state,
    /// when that isn't its first (before its first state it was empty, which is no refusal). A
    /// state gone while it was read is a retryable 409.
    async fn check_kept(&self, c: &SearchCluster, at_ms: u64) -> Result<()> {
        match self.data.history_floor_ms(&c.name).await? {
            Some(u64::MAX) => Err(ControlError::Conflict(format!("{}'s history moved while it was read; retry", c.name))),
            Some(floor) if at_ms < floor => Err(ControlError::Invalid(format!(
                "outside the history kept: the earliest moment {} can be branched or reset to is {}",
                c.name,
                floor.div_ceil(1000)
            ))),
            _ => Ok(()),
        }
    }

    /// Tells this node's store `c`'s window before anything here reads or keeps its history.
    /// Only its own (`history_s`), as its spec gives it: the store applies the node's default
    /// and maximum, which follow the fleet, so nothing is frozen here.
    fn register_window(&self, c: &SearchCluster) {
        self.data.set_history_window(&c.name, c.history_s.map(|s| s.max(0) as u64 * 1000));
    }

    fn apply(mut c: SearchCluster, o: ClusterOptions) -> Result<SearchCluster> {
        if let Some(v) = o.ip_allowlist {
            c.ip_allowlist = ip_rules(v)?;
        }
        if let Some(v) = o.reindex_whitelist {
            c.reindex_whitelist = whitelist_patterns(v)?;
        }
        if let Some(v) = o.cors {
            c.cors = cors_settings(v)?;
        }
        if let Some(v) = o.browser_per_minute {
            if v.is_some_and(|n| !(1..=search_server::browser::MAX_PER_MINUTE as i64).contains(&n)) {
                return Err(ControlError::Invalid(format!("browser_per_minute: 1 to {}", search_server::browser::MAX_PER_MINUTE)));
            }
            c.browser_per_minute = v;
        }
        if let Some(v) = o.spend_cap_usd {
            c.spend_cap_usd = crate::spend::check_cap(v)?;
        }
        if let Some(v) = o.flavor {
            c.flavor = v.to_ascii_lowercase();
        }
        if let Some(v) = o.idle_timeout_s {
            c.idle_timeout_s = v;
        }
        if let Some(v) = o.max_in_flight {
            c.max_in_flight = v;
        }
        if let Some(v) = o.max_body_mb {
            c.max_body_mb = v;
        }
        if let Some(v) = o.destructive_requires_name {
            c.destructive_requires_name = v;
        }
        if let Some(v) = o.protected {
            c.protected = v;
        }
        if let Some(v) = o.history_s {
            c.history_s = v;
        }
        match o.expires_at {
            None => {}
            Some(None) => c.expires_at = None,
            Some(Some(_)) => return Err(ControlError::Invalid("expires_at: only null, to keep a reset's undo copy".into())),
        }
        if o.backups.is_some() {
            return Err(ControlError::Invalid("backups: only when a cluster is made (change its snapshot policy through _slm)".into()));
        }
        Ok(c)
    }

    /// Fails when `c`'s name is taken: by a cluster, by data left in object storage, or held for a
    /// deleted cluster's tenant, when that's none of `by` ([`Store::insert_by`]). Every refusal
    /// reads the same ([`not_free`]), but for one that is only a moment and theirs.
    async fn check_free(&self, c: &SearchCluster, by: &[String]) -> Result<()> {
        let name = &c.name;
        // One being made or deleted has it too: a branch copied there now would go with what is
        // cleared. Whose it is hears that it's only a moment; nobody else hears there is one.
        if let Some(h) = self.store.name_holder(name).await? {
            let theirs = c.counted_toward().is_none_or(|who| h.of.as_deref() == Some(who));
            return Err(if h.going && theirs {
                ControlError::Conflict(format!("a search cluster with the name {name} is being made, deleted or brought back right now: try again in a moment"))
            } else {
                not_free()
            });
        }
        if self.wakes.is_deleting(name) || self.store.name_held(name, by).await? {
            return Err(not_free());
        }
        if self.data.cluster_exists(name).await? {
            tracing::warn!(cluster = name, "a search cluster's name isn't free: object storage already holds data under it");
            return Err(not_free());
        }
        Ok(())
    }

    /// Whom a copy of `of` that `made_by` makes may take a held name for ([`Store::insert_by`]).
    fn copy_for(&self, of: &SearchCluster, made_by: Option<&str>) -> Result<Vec<String>> {
        let home = match &of.project_id {
            Some(p) => Some(p.clone()),
            None => self.home_of(&of.id)?,
        };
        // One nobody is recorded for is held for the operator, though its home may be known here.
        let unsaid = (of.project_id.is_none() && of.owner.is_none() && made_by.is_none()).then(|| crate::store::OPERATORS.to_string());
        Ok(home.into_iter().chain(of.owner.clone()).chain(made_by.map(str::to_string)).chain(unsaid).collect())
    }

    /// Lets go of a deleted cluster's name before [`crate::store::NAME_HELD_S`] is over (the
    /// operator's): anyone can take it, and whoever does gets what's still sent to it.
    pub async fn free_name(&self, name: &str) -> Result<()> {
        if !self.store.free_name(name).await? {
            return Err(ControlError::NotFound(format!("the name {name} isn't held")));
        }
        tracing::info!(cluster = name, "a deleted search cluster's name was let go");
        Ok(())
    }

    async fn insert(&self, c: &SearchCluster, by: &[String], caps: Caps) -> Result<()> {
        Self::inserted(self.store.insert_by(c, by, caps).await?)
    }

    fn inserted(r: Inserted) -> Result<()> {
        match r {
            Inserted::Yes => Ok(()),
            Inserted::Taken => Err(not_free()),
            Inserted::Over(o) => Err(over(o)),
        }
    }

    /// Saves a cluster's settings, checking `caps` in the same transaction.
    async fn save(&self, c: &SearchCluster, caps: Caps) -> Result<()> {
        self.store.update(c, caps).await?.map_err(over)
    }

    fn fresh(&self, name: &str) -> SearchCluster {
        let d = &self.cfg.defaults;
        SearchCluster {
            id: new_id(),
            name: name.to_string(),
            region: self.cfg.region.clone(),
            flavor: d.flavor.clone(),
            password: random_string(32),
            idle_timeout_s: d.idle_timeout_s,
            max_in_flight: d.max_in_flight,
            max_body_mb: d.max_body_mb,
            destructive_requires_name: d.destructive_requires_name,
            parent_id: None,
            parent_at: None,
            created_at: now(),
            password_rotated_at: None,
            indices: 0,
            docs: 0,
            stored_bytes: 0,
            own_bytes: 0,
            loaded_on: None,
            wake_at: None,
            owner: None,
            made_by: None,
            restored_at: None,
            ip_allowlist: Vec::new(),
            cors: None,
            browser_per_minute: None,
            inherit_pending: false,
            reindex_whitelist: Vec::new(),
            protected: false,
            project_id: None,
            parent_now: false,
            spend_cap_usd: None,
            spend_capped_at: None,
            history_s: None,
            expires_at: None,
            kept_bytes: 0,
            history_from: None,
            delete_stopped: None,
        }
    }

    /// A new, empty cluster, `owner`'s (a signed-in person's `usr_…`; `None`: the operator's).
    /// Past one of `caps` for the owner it is refused (409). Nothing is written to object storage
    /// until it is first used. A home in a workspace project hands it to the project later
    /// ([`crate::store::Store::disown`]).
    ///
    /// It gets the daily snapshot policy [`DEFAULT_POLICY`] (`SearchConfig::default_backup_days`)
    /// unless `backups` is `false`, which loads it once to put the policy.
    pub async fn create(&self, name: &str, o: ClusterOptions, owner: Option<&str>, caps: Caps) -> Result<SearchCluster> {
        self.create_in(name, o, owner, None, caps).await
    }

    /// [`Self::create`] for workspace project `project`, which gets it as its home once it's made:
    /// named here only so the project can take a name again that one of its clusters had.
    pub async fn create_in(&self, name: &str, mut o: ClusterOptions, owner: Option<&str>, project: Option<&str>, caps: Caps) -> Result<SearchCluster> {
        let backups = o.backups.take().unwrap_or(true);
        self.check_history(&o)?;
        let c = Self::apply(SearchCluster { owner: owner.map(str::to_string), ..self.fresh(name) }, o)?;
        self.check(&c)?;
        let by: Vec<String> = project.into_iter().chain([owner.unwrap_or(crate::store::OPERATORS)]).map(str::to_string).collect();
        self.check_free(&c, &by).await?;
        self.insert(&c, &by, caps).await?;
        self.store.set_stats(&c.id, c.created_at, 0, 0, 0).await?;
        self.open_always_on(&c).await;
        if backups && let Err(e) = self.put_default_backups(&c).await {
            // The cluster is made either way; its policy can be put like any other.
            tracing::warn!(cluster = c.name, error = %e, "putting a new search cluster's daily snapshot policy failed");
        }
        Ok(c)
    }

    /// Puts [`DEFAULT_POLICY`] on new cluster `c`: a snapshot into the default repository every
    /// day at a time of its own (spread over the day by its id, so a fleet's clusters don't all
    /// wake at once), each kept `default_backup_days` days (at least one), and retention run a
    /// minute after it, within the same load. An ordinary policy from then on: listed, changed or deleted
    /// through `_slm` (`_plugins/_sm` on an OpenSearch-flavor cluster), paused on its branches.
    async fn put_default_backups(&self, c: &SearchCluster) -> anyhow::Result<()> {
        let (Some(repo), days) = (self.cfg.default_repository.as_deref(), self.cfg.default_backup_days) else { return Ok(()) };
        if days == 0 {
            return Ok(());
        }
        let at = c.id.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b))) % 1440;
        // Retention a minute after the snapshot: one wake does both.
        let retain = (at + 1) % 1440;
        let calls: Vec<(&str, String, Value)> = match dialect(&c.flavor).unwrap_or(Dialect::Elasticsearch) {
            Dialect::OpenSearch => vec![(
                "POST",
                format!("/_plugins/_sm/policies/{DEFAULT_POLICY}"),
                json!({
                    "description": format!("roll: a snapshot every day, kept {days} days"),
                    "creation": { "schedule": { "cron": { "expression": format!("{} {} * * *", at % 60, at / 60), "timezone": "UTC" } } },
                    "deletion": {
                        "schedule": { "cron": { "expression": format!("{} {} * * *", retain % 60, retain / 60), "timezone": "UTC" } },
                        "condition": { "max_age": format!("{days}d"), "min_count": 1 }
                    },
                    "snapshot_config": { "repository": repo, "include_global_state": true }
                }),
            )],
            _ => vec![
                (
                    "PUT",
                    format!("/_slm/policy/{DEFAULT_POLICY}"),
                    json!({
                        "schedule": format!("0 {} {} * * ?", at % 60, at / 60),
                        "name": "<daily-snap-{now/d}>",
                        "repository": repo,
                        "config": { "include_global_state": true },
                        "retention": { "expire_after": format!("{days}d"), "min_count": 1 }
                    }),
                ),
                ("PUT", "/_cluster/settings".into(), json!({ "persistent": { "slm.retention_schedule": format!("0 {} {} * * ?", retain % 60, retain / 60) } })),
            ],
        };
        for (method, path, body) in calls {
            let r = self.call(c, EsRequest::json(method, &path, serde_json::to_vec(&body)?)).await;
            anyhow::ensure!(r.status < 300, "{method} {path} answered {}: {}", r.status, String::from_utf8_lossy(&r.body).chars().take(300).collect::<String>());
        }
        Ok(())
    }

    /// Loads a cluster that never unloads (`idle_timeout_s` 0) when it isn't loaded anywhere:
    /// it is up from the moment it exists (or the setting changes, or a node starts), not from
    /// its first request. A failure leaves it to wake with that request.
    pub(crate) async fn open_always_on(&self, c: &SearchCluster) {
        // One at its spend cap takes no work: loaded again once the cap lifts.
        if c.idle_timeout_s != 0 || c.spend_capped_at.is_some() || self.node.get_loaded(&c.name).is_some() || self.wakes.is_deleting(&c.name) {
            return;
        }
        // On a fleet, the node it's placed on loads it (taking its lease).
        if let Some(l) = self.cluster_leases()
            && l.cluster().preferred(&crate::cluster::key(&c.name)).is_none_or(|n| n.id != l.cluster().node_id())
        {
            return;
        }
        if let Err(e) = self.node.open(spec_for(c)).await {
            tracing::info!(cluster = c.name, error = %e, "loading an always-on cluster failed; its first request wakes it");
        }
    }

    /// [`Self::open_always_on`] for every always-on cluster of the catalog, in the background: when a
    /// node starts, and on a fleet again every few lease periods, so the clusters a stopped node
    /// held come back up on the nodes they're placed on now.
    fn start_always_on(&self) {
        let Some(me) = self.me.get().cloned() else { return };
        tokio::spawn(async move {
            loop {
                let Some(c) = me.upgrade() else { return };
                let every = c.cluster_leases().map(|l| l.cluster().config().lease_ttl.saturating_mul(3));
                match c.store.always_on().await {
                    Ok(all) => {
                        for cluster in &all {
                            c.open_always_on(cluster).await;
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "listing always-on search clusters failed"),
                }
                drop(c);
                let Some(every) = every else { return };
                tokio::time::sleep(every).await;
            }
        });
    }

    /// A new cluster with `parent`'s indices, as they are now or as they were at `at` (Unix
    /// seconds, within the history window). Instant: the branch's commit points name the
    /// parent's segments, nothing is copied. Settings and the owner come from the parent (settings
    /// unless given), but not its `reindex_whitelist`: the remotes the parent reads from are the
    /// parent's (a branch whitelists its own). The parent's CORS origins, IP allowlist and
    /// browser rate stay; its browser keys don't. The branch counts toward the owner's `caps`; a
    /// branch of a cluster with no owner counts toward `made_by`, the person making it (none for
    /// the operator's). In a
    /// fleet, call it on the node holding the parent (the API forwards there): a loaded parent
    /// is committed first, so the branch sees every acknowledged write. `parent` is the cluster
    /// the caller was checked against: it is read again by its id, never its name, so a cluster
    /// that took the name meanwhile is never branched in its place.
    ///
    /// The branch's row takes the name before anything is copied, hidden from every lookup, on
    /// whichever node, until the copy is whole; whoever doesn't get the name writes and clears
    /// nothing under it. A branch that fails goes again; one whose node died goes with the sweep
    /// ([`Self::sweep_hidden`]). It runs on a task of its own, as a delete does, so a request that
    /// goes away doesn't stop it halfway.
    pub async fn branch(&self, parent: &SearchCluster, name: &str, at: Option<i64>, o: ClusterOptions, made_by: Option<&str>, caps: Caps) -> Result<SearchCluster> {
        let me = self.arc_for_operation()?;
        let (parent, name, made_by) = (parent.clone(), name.to_string(), made_by.map(str::to_string));
        tokio::spawn(async move { me.branch_run(&parent, &name, at, o, made_by.as_deref(), caps).await }).await.map_err(|e| ControlError::Internal(anyhow::anyhow!("the branch stopped: {e}")))?
    }

    async fn branch_run(&self, parent: &SearchCluster, name: &str, at: Option<i64>, o: ClusterOptions, made_by: Option<&str>, caps: Caps) -> Result<SearchCluster> {
        let p = self.store.get(&parent.id).await?.ok_or_else(|| ControlError::NotFound(format!("no search cluster {}", parent.id)))?;
        // Side by side with other branches of it, never while it is reset or deleted: a reset
        // carried out mid-copy would give the branch some of each.
        let _op = self.operation(&p, false, "branch")?;
        self.check_history(&o)?;
        let now = now();
        if let Some(t) = at {
            self.check_window(&p, t, now)?;
        }
        let fresh = self.fresh(name);
        // Who may reach it, unless given: the parent's when the branch is whole, so an address
        // taken off the parent's list during the copy isn't let in here.
        let given = [o.ip_allowlist.is_some(), o.cors.is_some(), o.browser_per_minute.is_some()];
        let parents: Vec<&str> = crate::store::REACH.into_iter().zip(given).filter(|(_, given)| !given).map(|(c, _)| c).collect();
        // Settings, owner and last-known figures from the parent; identity and secret of its own.
        let c = Self::apply(
            SearchCluster {
                id: fresh.id,
                name: fresh.name,
                region: fresh.region,
                password: fresh.password,
                created_at: fresh.created_at,
                password_rotated_at: None,
                parent_id: Some(p.id.clone()),
                parent_at: Some(at.unwrap_or(now).min(now)),
                // Its first load marks what it inherits (`search_es::branch`).
                inherit_pending: true,
                parent_now: at.is_none(),
                // A cap of its own, starting at the parent's; reached by its own spending only.
                spend_capped_at: None,
                made_by: made_by.filter(|_| p.owner.is_none()).map(str::to_string),
                // The remotes the parent may read from aren't the branch's.
                reindex_whitelist: Vec::new(),
                // Its own life: never its parent's expiry, nothing kept yet.
                expires_at: None,
                kept_bytes: 0,
                delete_stopped: None,
                ..p.clone()
            },
            o,
        )?;
        // Never protected, whatever the parent is or the options say (a preview's copy); in a
        // project only once its home there is recorded (rolld's homes).
        let c = SearchCluster { protected: false, project_id: None, ..c };
        self.check(&c)?;
        let by = self.copy_for(&p, made_by)?;
        self.check_free(&c, &by).await?;
        // A parent that was never written to has nothing to copy: the branch starts empty too.
        let has_data = self.data.cluster_exists(&p.name).await?;
        if has_data {
            // What it holds, a reset waiting for its next load included.
            self.finish_pending_reset(&p).await?;
        }
        let claim = random_string(16);
        let since = self.cfg.claim_clock.now();
        Self::inserted(self.store.insert_making(&c, &by, caps, &claim, since.unix()).await?)?;
        let held = self.held(&c.id, &claim, since);
        let mut left = Left::Nothing;
        let mut made = Ok(());
        if has_data {
            made = self.copy_branch(&held, &p, &c, at, &mut left).await;
        }
        if made.is_ok() {
            // The owner's caps once more: it didn't count until now.
            made = match self.store.finish_making(&c.id, &claim, caps, &parents).await {
                Ok(Ok(true)) => Ok(()),
                Ok(Ok(false)) => Err(gave_up(&format!("making branch {}", c.name), Lapsed.into())),
                Ok(Err(o)) => Err(over(o)),
                Err(e) => Err(e.into()),
            };
        }
        if let Err(e) = made {
            self.unmake(&held, &c.name, &claim, left).await;
            return Err(e);
        }
        // As it was stored: some of it is the parent's from just now.
        let c = self.store.get(&c.id).await.ok().flatten().unwrap_or(c);
        self.store.set_stats(&c.id, now, c.indices, c.docs, c.stored_bytes).await?;
        // The parent's recorded figures may be a metering interval old: read the branch's own
        // from its commit points now, so it shows what it holds at once.
        let mut c = c;
        match self.refresh_stats(&c.id, now_ms()).await {
            Ok(()) => {
                if let Ok(Some(fresh)) = self.store.get(&c.id).await {
                    (c.indices, c.docs, c.stored_bytes) = (fresh.indices, fresh.docs, fresh.stored_bytes);
                }
            }
            Err(e) => {
                tracing::warn!(cluster = c.name, error = %e, "reading a new branch's figures failed");
                self.meter.mark_dirty(&c.id);
            }
        }
        Ok(c)
    }

    /// Copies `p` to its branch `c`, whose name `held` has. `left`: what is under it when it fails.
    async fn copy_branch(&self, held: &Held<'_>, p: &SearchCluster, c: &SearchCluster, at: Option<i64>, left: &mut Left) -> Result<()> {
        let still = held.still();
        let what = format!("making branch {}", c.name);
        let at_ms = at.map(|t| (t.max(0) as u64).saturating_mul(1000));
        let copy = async {
            if at.is_none() {
                // What a loaded parent acknowledged, in its commit points.
                self.node.flush(&p.name).await?;
            }
            self.data.branch_while(&p.name, &c.name, at_ms, false, &still).await
        };
        *left = Left::Copied;
        if let Err(e) = held.run(copy).await {
            // A write it dropped may still arrive after a clearing.
            if e.is::<Lapsed>() {
                *left = Left::Unknown;
            }
            let msg = e.to_string();
            if msg == format!("cluster [{}] already exists", c.name) {
                *left = Left::Nothing;
                return Err(not_free());
            }
            // No state at or before the point: the parent was still empty then, if its first
            // state is still kept; otherwise that history is gone (400).
            if !(at.is_some() && msg.contains("has no retained state at or before")) {
                return Err(gave_up(&what, e));
            }
            self.check_kept(p, at_ms.unwrap_or(0)).await?;
        }
        // Never left with security older than its parent's: a key revoked since `at`, or while
        // this was copied, would work.
        held.run(self.adopt_current_security(p, c, &still)).await.map_err(|e| {
            if e.is::<Lapsed>() {
                *left = Left::Unknown;
            }
            gave_up(&what, e)
        })
    }

    /// Removes a branch that wasn't finished: what it copied, then its row, while `claim` holds it.
    /// `false` when it's somebody else's by now, or live, or it failed, or it can't tell what is
    /// `left`: the claim lapses then, and the sweep comes for it.
    async fn unmake(&self, held: &Held<'_>, name: &str, claim: &str, left: Left) -> bool {
        let cleared = match left {
            Left::Nothing => Ok(()),
            Left::Copied => held.clear(&self.data, name).await,
            Left::Unknown => return false,
        };
        let r = match cleared {
            Ok(()) => self.store.drop_making(held.id, claim).await,
            Err(e) => Err(e),
        };
        r.unwrap_or_else(|e| {
            tracing::warn!(cluster = name, error = %e, "removing a search branch that wasn't finished failed; tried again later, the name stays taken until then");
            false
        })
    }

    /// Branch `c` of `p`, just copied, takes `p`'s security as it is now, not as it was when the
    /// copy began or at the point it was made for: keys revoked, tokens invalidated, users deleted
    /// and passwords changed since stay so (`search_es::xpack::security::adopt_current_security`).
    /// `p` saves such a change before it answers it, so its stored state has it. Written to the
    /// branch's stored state while lookups don't see it yet, so nothing can load the older one
    /// meanwhile; not written when nothing changed.
    async fn adopt_current_security(&self, p: &SearchCluster, c: &SearchCluster, still: &search_store::Still) -> anyhow::Result<()> {
        let Some(branch) = self.data.read_cluster(&c.name).await? else { return Ok(()) };
        let Some(current) = self.data.read_cluster(&p.name).await? else { return Ok(()) };
        if branch.json == current.json {
            return Ok(());
        }
        let dialect = dialect(&c.flavor).unwrap_or(Dialect::Elasticsearch);
        let Some(json) = search_es::xpack::security::adopt_current_security(&branch.json, &current.json, dialect, now_ms())? else { return Ok(()) };
        self.data.write_cluster_while(&c.name, &search_store::ClusterState::of_history(json, branch.history), still).await?;
        Ok(())
    }

    /// Resets cluster `b` in place to `from`, a copy of it made without `at` (roll previews'
    /// restore points, the undo copy a reset to a moment keeps), for which the caller needs Write
    /// on `from` as for branching it: its indices, data streams and their aliases become
    /// `from`'s, and the rest stays its own: its id, name, parent, password, data key, browser
    /// keys and their origins, users, keys and settings (`search_es::branch::reset_state`).
    /// Anything else for `from` is refused (400).
    ///
    /// One operation at a time per cluster: a delete, another reset or a branch of it running
    /// answers 409. It runs on a task of its own, so a request that goes away doesn't stop it
    /// halfway. The cluster is unloaded for it (its running requests are waited for, 409 if they
    /// don't end within 30 s) and refuses requests meanwhile. The reset is recorded durably,
    /// everything it applies kept under the cluster ([`search_store::Store::begin_reset`], which
    /// on a fleet claims the cluster first), and carried out by the load that follows, before the
    /// cluster answers anything: through the manifests' compare-and-swap, as commit points that
    /// name `from`'s segments. Answers once that load is done and the reset applied; otherwise
    /// [`ControlError::NotReset`]: dropped (409, the cluster written meanwhile by an owner that
    /// didn't see it) or pending (503, the load failed and the next one applies it). Any other
    /// error isn't known to have put the reset in place; a retry converges (a reset completes a
    /// pending one first).
    pub async fn reset(&self, b: &SearchCluster, from: &SearchCluster) -> Result<SearchCluster> {
        if b.id == from.id {
            return Err(ControlError::Invalid("from: a cluster can't be reset to itself".into()));
        }
        if from.parent_id.as_deref() != Some(b.id.as_str()) || !from.parent_now {
            return Err(ControlError::Invalid(format!("from: {} isn't a copy of {} made from it as it was then (a branch of it made without `at`)", from.name, b.name)));
        }
        if from.flavor != b.flavor {
            return Err(ControlError::Invalid(format!("from: {} is {}, {} is {}", from.name, from.flavor, b.name, b.flavor)));
        }
        let me = self.arc_for_operation()?;
        let (b, from) = (b.clone(), from.clone());
        let r = tokio::spawn(async move { me.reset_run(&b, ResetTo::Copy(&from)).await }).await;
        Ok(r.map_err(|e| ControlError::Internal(anyhow::anyhow!("the reset stopped: {e}")))??.0)
    }

    /// Resets cluster `b` in place to how it was at `at` (Unix seconds, inside its window,
    /// [`Control::window_s`]): its indices, data streams and their aliases as they were then;
    /// everything else stays as it is now, as [`Control::reset`] keeps it (users, API keys,
    /// roles, password, browser keys, templates, pipelines, snapshot policies and settings),
    /// so a key made since keeps working and one revoked since stays revoked.
    ///
    /// What it holds now is kept first, while it is locked out, as its undo copy: a branch of it
    /// made now (`made_by`'s, counted toward `caps` as any branch), deleted on its own once
    /// `b`'s window has passed (`expires_at`, at least an hour; `PATCH {"expires_at": null}`
    /// keeps it). [`Control::reset`] of `b` to it undoes this reset. What it held at `at` is
    /// read from its history as a point-in-time copy under a name no cluster can have, which
    /// the recorded reset no longer needs and which goes right after. Then as [`Control::reset`]:
    /// the same lock, record, fencing and outcomes. Returns `b` and the undo copy.
    pub async fn reset_at(&self, b: &SearchCluster, at: i64, made_by: Option<&str>, caps: Caps) -> Result<(SearchCluster, SearchCluster)> {
        self.check_window(b, at, now())?;
        let me = self.arc_for_operation()?;
        let (b, made_by) = (b.clone(), made_by.map(str::to_string));
        let r = tokio::spawn(async move { me.reset_run(&b, ResetTo::At { at, made_by: made_by.as_deref(), caps }).await }).await;
        let (c, undo) = r.map_err(|e| ControlError::Internal(anyhow::anyhow!("the reset stopped: {e}")))??;
        Ok((c, undo.ok_or_else(|| ControlError::Internal(anyhow::anyhow!("a reset to a moment kept no undo copy")))?))
    }

    async fn reset_run(&self, b: &SearchCluster, to: ResetTo<'_>) -> Result<(SearchCluster, Option<SearchCluster>)> {
        let _op = self.operation(b, true, "reset")?;
        // On a fleet, its lease for the whole reset: a handoff waits for it.
        let lease = match self.cluster_leases() {
            Some(l) => match l.cluster().lease(&crate::cluster::key(&b.name)).await.map_err(|e| ControlError::Internal(anyhow::anyhow!("{e}")))? {
                Some(g) => Some(g),
                None => return Err(ControlError::Conflict(format!("cluster {} is served by another node; retry", b.name))),
            },
            None => None,
        };
        // A reset recorded by an earlier call whose load failed is carried out first; while it
        // can't be, this one isn't recorded (a retryable 409, never this reset's 503).
        if let Err(e) = self.finish_pending_reset(b).await {
            return Err(ControlError::Conflict(format!("an earlier reset of {} is still pending and couldn't be completed, so this one wasn't recorded; retry: {e}", b.name)));
        }
        // Its source can't be deleted while it's read (an empty copy reads the same as a deleted
        // one): side by side with its branches, never during its delete.
        let _from_op = match to {
            ResetTo::Copy(from) => Some(self.operation(from, false, "reset")?),
            ResetTo::At { .. } => None,
        };
        let lock = self.lock_out(b, None).await?;
        let r = match to {
            ResetTo::Copy(from) => self.reset_inner(b, from, lease.as_ref()).await.map(|t| (t, None)),
            ResetTo::At { at, made_by, caps } => self.reset_inner_at(b, at, made_by, caps, lease.as_ref()).await.map(|(t, u)| (Some(t), Some(u))),
        };
        {
            let _g = self.specs.lock().await;
            lock.end();
            self.apply_spec(&b.name).await;
        }
        let (ticket, undo) = r?;
        let kept = undo.as_ref().map(|u| format!(" (what it held is kept as {}: reset it to that to undo)", u.name)).unwrap_or_default();
        if let Some(u) = &undo
            && let Err(e) = self.refresh_stats(&u.id, now_ms()).await
        {
            tracing::warn!(cluster = u.name, error = %e, "reading a reset's undo copy's figures failed");
            self.meter.mark_dirty(&u.id);
        }
        let Some(ticket) = ticket else { return Ok((self.get(&b.id).await?, undo)) };
        // The load carries the reset out before anything reads the cluster.
        if let Err(e) = self.node.open(spec_for(b)).await {
            // That load may have decided the reset before failing: a drop is said as one.
            if let Ok(search_store::ResetOutcome::Dropped(why)) = self.data.reset_outcome(&b.name, ticket).await {
                return Err(ControlError::NotReset { pending: false, message: format!("the reset of {} was dropped, and it stays as it was: {why}{kept}", b.name) });
            }
            tracing::warn!(cluster = b.name, error = %e, "loading a reset cluster failed; its next load carries the reset out");
            return Err(ControlError::NotReset { pending: true, message: format!("{} is reset; loading it failed and its next load completes it: {e}{kept}", b.name) });
        }
        match self.data.reset_outcome(&b.name, ticket).await? {
            search_store::ResetOutcome::Applied => {}
            search_store::ResetOutcome::Dropped(why) => {
                return Err(ControlError::NotReset { pending: false, message: format!("the reset of {} was dropped, and it stays as it was: {why}{kept}", b.name) });
            }
            search_store::ResetOutcome::Pending => return Err(ControlError::NotReset { pending: true, message: format!("{} is reset; its next load completes it{kept}", b.name) }),
        }
        if let Err(e) = self.refresh_stats(&b.id, now_ms()).await {
            tracing::warn!(cluster = b.name, error = %e, "reading a reset cluster's figures failed");
            self.meter.mark_dirty(&b.id);
        }
        Ok((self.get(&b.id).await?, undo))
    }

    /// Unloads `b`, keeps its undo copy and records its reset to `at` ([`Control::reset_at`]).
    ///
    /// The reset is marked on `b`'s row before anything is made ([`Store::set_reset_marker`]:
    /// when, in ms, and the undo copy's name) and unmarked once what it made is either kept or
    /// removed, so what a crash midway leaves is found and removed ([`Control::clean_reset`]): by
    /// the next reset of `b`, or the purge sweep once the mark is an hour old. The point-in-time
    /// copy's name comes from `b`'s id and the mark's time (`reset_<id>_<ms>`), which no cluster
    /// can have, so a clean-up only ever removes the copy of the mark it read.
    async fn reset_inner_at(&self, b: &SearchCluster, at: i64, made_by: Option<&str>, caps: Caps, lease: Option<&roll_cluster::Guard>) -> Result<(search_store::ResetTicket, SearchCluster)> {
        self.settle(&b.name).await;
        if !self.unload_retrying(&b.name, Duration::from_secs(30)).await {
            return Err(ControlError::Conflict(format!("cluster {} has requests running; retry", b.name)));
        }
        if !self.data.cluster_exists(&b.name).await? {
            return Err(ControlError::Invalid(format!("{} has never stored anything: it has no earlier moment to reset to", b.name)));
        }
        if lease.is_some_and(|g| !g.is_valid()) {
            return Err(ControlError::Conflict(format!("cluster {} moved to another node; retry", b.name)));
        }
        // The store's cluster states bound `at` whatever the window says (one that grew since the
        // history before it was pruned). Shards' history is the catalog's floor's to keep
        // (`history_from`, every node keeping the fleet's window: `refresh_history_windows`).
        let at_ms = (at.max(0) as u64).saturating_mul(1000);
        self.check_kept(b, at_ms).await?;
        let dialect = dialect(&b.flavor).unwrap_or(Dialect::Elasticsearch);
        if self.data.read_cluster(&b.name).await?.is_some_and(|st| search_es::branch::has_followers(&st.json, dialect).unwrap_or(true)) {
            return Err(ControlError::Invalid(format!("{} has follower indices (cross-cluster replication): unfollow them before resetting it to a moment", b.name)));
        }
        // A reset a crash left behind is removed first (this node holds `b`'s operation and lease);
        // this one is marked before it makes anything.
        if let Some((started, undo)) = self.store.reset_marker(&b.id).await? {
            self.clean_reset(&b.id, started, undo.as_deref()).await?;
        }
        let name = undo_name(&b.name);
        let started = now_ms().max(1);
        self.store.set_reset_marker(&b.id, started, &name).await?;
        let undo = self.keep_undo(b, &name, made_by, caps).await;
        let r = match &undo {
            Ok(_) => self.reset_to_moment(b, at_ms, &reset_copy(&b.id, started), lease).await,
            Err(_) => Ok(None),
        };
        let r = match (undo, r) {
            (Ok(u), Ok(Some(t))) => Ok((t, u)),
            (Err(e), _) => Err(e),
            (Ok(u), Err(e)) => {
                // Kept while the reset may still apply (its intent recorded); otherwise it would
                // only repeat the cluster.
                if !self.data.reset_pending(&b.name).await.unwrap_or(true) {
                    self.drop_undo(&u).await;
                }
                Err(e)
            }
            (Ok(_), Ok(None)) => unreachable!("a reset to a moment records one"),
        };
        // Its point-in-time copy goes, and an undo copy left without a row; then it's unmarked (a
        // failure leaves the mark for the sweep).
        if let Err(e) = self.clean_reset(&b.id, started, Some(&name)).await {
            tracing::warn!(cluster = b.name, error = %e, "removing what a reset made failed; the sweep retries");
        }
        r
    }

    /// Removes an undo copy that isn't needed: its row, then its storage.
    async fn drop_undo(&self, u: &SearchCluster) {
        if let Err(e) = self.store.delete(&u.id).await {
            tracing::warn!(cluster = u.name, error = %e, "removing an unused undo copy's row failed; it expires on its own");
        } else if let Err(e) = self.data.delete_cluster(&u.name).await {
            tracing::warn!(cluster = u.name, error = %e, "removing an unused undo copy's storage failed");
        }
    }

    /// Removes what the reset to a moment of cluster `id` marked at `started` (ms) left
    /// ([`Control::reset_inner_at`]'s mark): its point-in-time copy, and its undo copy `undo`'s
    /// storage when no cluster row has that name (the crash came before the row; while the
    /// storage is there no cluster can take the name). Then unmarks it, only if that is still
    /// its mark. The caller holds the cluster's operation (and on a fleet its lease), or it is
    /// deleted.
    async fn clean_reset(&self, id: &str, started: i64, undo: Option<&str>) -> Result<()> {
        self.data.delete_cluster(&reset_copy(id, started)).await?;
        // #1559 marked in seconds and named the copy `reset_<id>`: a mark that small is one of
        // its (ms marks are past 10^12 since 2001).
        if started < 100_000_000_000 {
            self.data.delete_cluster(&format!("reset_{id}")).await?;
        }
        if let Some(u) = undo
            && !self.store.name_in_use(u).await?
        {
            self.data.delete_cluster(u).await?;
        }
        self.store.clear_reset_marker(id, started).await?;
        Ok(())
    }

    /// The purge sweep's part: what resets marked before `before` (ms) and never finished left
    /// ([`Control::clean_reset`]), each under its cluster's lease and operation like a reset
    /// (one held elsewhere, or busy here, is left for a later pass), its mark read again first.
    async fn sweep_resets(&self, before: i64) -> Result<usize> {
        let mut cleaned = 0;
        let mut after: Option<(String, i64)> = None;
        loop {
            let page = self.store.stale_resets(before, after.as_ref().map(|(id, t)| (*t, id.as_str()))).await?;
            let Some(last) = page.last() else { break };
            after = Some(last.clone());
            for (id, _) in page {
                // Live: as its owner would run a reset. Deleted: nothing can reset it.
                let live = self.store.get(&id).await?;
                let _op = match &live {
                    Some(c) => match self.operation(c, true, "clean-up") {
                        Ok(op) => Some(op),
                        Err(_) => continue,
                    },
                    None => None,
                };
                // One its owner holds is cleaned there, as it loads ([`Control::clean_on_load`]).
                let _lease = match (&live, self.cluster_leases()) {
                    (Some(c), Some(l)) => match l.cluster().lease(&crate::cluster::key(&c.name)).await {
                        Ok(Some(g)) => Some(g),
                        _ => continue,
                    },
                    _ => None,
                };
                // Read again under them: a reset that began since has its own, fresh mark.
                let Some((started, undo)) = self.store.reset_marker(&id).await? else { continue };
                if started >= before {
                    continue;
                }
                match self.clean_reset(&id, started, undo.as_deref()).await {
                    Ok(()) => cleaned += 1,
                    Err(e) => tracing::warn!(cluster = id, error = %e, "removing what an unfinished reset left failed; retried later"),
                }
            }
        }
        Ok(cleaned)
    }

    /// The undo copy of `b`, named `name` ([`Control::reset_at`]): a branch of it as it is now
    /// (it is unloaded, so its storage is all it holds) that expires once `b`'s window has
    /// passed. Never always-on (it would hold memory and an always-on slot).
    async fn keep_undo(&self, b: &SearchCluster, name: &str, made_by: Option<&str>, caps: Caps) -> Result<SearchCluster> {
        let now = now();
        let fresh = self.fresh(name);
        let u = SearchCluster {
            id: fresh.id,
            name: fresh.name,
            region: fresh.region,
            password: fresh.password,
            created_at: fresh.created_at,
            password_rotated_at: None,
            parent_id: Some(b.id.clone()),
            parent_at: Some(now),
            inherit_pending: true,
            parent_now: true,
            made_by: made_by.filter(|_| b.owner.is_none()).map(str::to_string),
            reindex_whitelist: Vec::new(),
            protected: false,
            project_id: None,
            idle_timeout_s: if b.idle_timeout_s == 0 { self.cfg.defaults.idle_timeout_s.max(1) } else { b.idle_timeout_s },
            expires_at: Some(now + self.window_s(b).max(3600)),
            kept_bytes: 0,
            history_from: None,
            delete_stopped: None,
            ..b.clone()
        };
        self.check(&u)?;
        let by = self.copy_for(b, made_by)?;
        self.check_free(&u, &by).await?;
        if let Some(owner) = u.counted_toward()
            && let Some(o) = self.store.check_caps(owner, u.idle_timeout_s, caps).await?
        {
            return Err(over(o));
        }
        // Its security is `b`'s of now: `b` is locked out and unloaded, so nobody can revoke or
        // change anything in it while it's copied.
        self.data.branch(&b.name, &u.name, None).await.map_err(refused_or_internal)?;
        // A failed insert leaves storage under a name the reset's mark names: the mark's clean-up
        // removes it.
        Self::inserted(self.store.insert_copy(&u, &by, caps).await?)?;
        self.store.set_stats(&u.id, now, b.indices, b.docs, b.stored_bytes).await?;
        Ok(u)
    }

    /// Records `b`'s reset to how it was at `at_ms`: a point-in-time copy of it ([`reset_copy`]),
    /// the reset from it (the recorded reset keeps its own copies of what it applies, so the
    /// caller removes the copy). One still empty at `at` resets to no indices: only when its first
    /// state is still kept and is later than `at`; otherwise that history is gone (400).
    async fn reset_to_moment(&self, b: &SearchCluster, at_ms: u64, then: &str, lease: Option<&roll_cluster::Guard>) -> Result<Option<search_store::ResetTicket>> {
        let dialect = dialect(&b.flavor).unwrap_or(Dialect::Elasticsearch);
        match self.data.branch(&b.name, then, Some(at_ms)).await {
            Ok(()) => {}
            Err(e) if e.to_string().contains("has no retained state at or before") => self.check_kept(b, at_ms).await?,
            Err(e) => return Err(refused_or_internal(e)),
        }
        // An index that followed a leader at `at` (unfollowed since) would come back without its
        // follow cursor, older than `at`.
        if self.data.read_cluster(then).await?.is_some_and(|st| search_es::branch::has_followers(&st.json, dialect).unwrap_or(true)) {
            return Err(ControlError::Invalid(format!("{} had follower indices (cross-cluster replication) at that moment: it can't be reset to it", b.name)));
        }
        let parent = match b.parent_id.as_deref() {
            Some(id) => self.store.live_name(id).await?,
            None => None,
        };
        let ticket = self.data.begin_reset(&b.name, then, parent.as_deref(), lease.is_some(), |now, then| search_es::branch::reset_state(now, then, dialect)).await.map_err(refused_or_internal)?;
        if lease.is_some_and(|g| !g.is_valid()) {
            self.data.cancel_reset(&b.name, "the cluster moved to another node").await?;
            return Err(ControlError::Conflict(format!("cluster {} moved to another node; retry", b.name)));
        }
        Ok(Some(ticket))
    }

    /// Unloads `b` and records its reset; `None` when there is nothing to reset (neither has
    /// stored anything).
    async fn reset_inner(&self, b: &SearchCluster, from: &SearchCluster, lease: Option<&roll_cluster::Guard>) -> Result<Option<search_store::ResetTicket>> {
        self.settle(&b.name).await;
        if !self.unload_retrying(&b.name, Duration::from_secs(30)).await {
            return Err(ControlError::Conflict(format!("cluster {} has requests running; retry", b.name)));
        }
        if !self.data.cluster_exists(&b.name).await? {
            if !self.data.cluster_exists(&from.name).await? {
                return Ok(None);
            }
            // Nothing of its own to keep (not even its security): it never stored anything.
            return Err(ControlError::Invalid(format!("{} has never stored anything; write to it once before resetting it", b.name)));
        }
        let lost = || ControlError::Conflict(format!("cluster {} moved to another node; retry", b.name));
        if lease.is_some_and(|g| !g.is_valid()) {
            return Err(lost());
        }
        let dialect = dialect(&b.flavor).unwrap_or(Dialect::Elasticsearch);
        // The data it shares is its parent's, whatever its shards say now (all deleted or made
        // since): what its `own_bytes` is counted against.
        let parent = match b.parent_id.as_deref() {
            // A parent whose delete is in flight still names the lineage (a failed delete brings
            // it back).
            Some(id) => self.store.live_name(id).await?,
            None => None,
        };
        let ticket = self
            .data
            .begin_reset(&b.name, &from.name, parent.as_deref(), lease.is_some(), |branch, copy| search_es::branch::reset_state(branch, copy, dialect))
            .await
            .map_err(refused_or_internal)?;
        // A copy deleted while it was read (its catalog row goes after its storage) gives
        // nothing to reset to: the reset is given up before anything loads it.
        let gone = match self.store.get(&from.id).await {
            Ok(row) => row.is_none(),
            Err(e) => {
                tracing::warn!(cluster = from.name, error = %e, "checking a reset's source failed");
                true
            }
        };
        if gone || lease.is_some_and(|g| !g.is_valid()) {
            self.data.cancel_reset(&b.name, if gone { "its source was deleted" } else { "the cluster moved to another node" }).await?;
            return Err(if gone { ControlError::Conflict(format!("from: {} was deleted meanwhile; nothing was reset", from.name)) } else { lost() });
        }
        Ok(Some(ticket))
    }

    /// Claims `c` for an operation (409 while one that excludes it runs): a delete or a reset
    /// alone (`alone`), branches of it side by side, never during either.
    fn operation(&self, c: &SearchCluster, alone: bool, what: &str) -> Result<Operation<'_>> {
        let mut ops = self.operations.lock();
        match (ops.get_mut(&c.id), alone) {
            (None, true) => {
                ops.insert(c.id.clone(), Ops::Alone);
            }
            (None, false) => {
                ops.insert(c.id.clone(), Ops::Branches(1));
            }
            (Some(Ops::Branches(n)), false) => *n += 1,
            _ => return Err(ControlError::Conflict(format!("cluster {} is being deleted, reset or branched; retry the {what} once that's done", c.name))),
        }
        Ok(Operation { control: self, id: c.id.clone() })
    }

    /// Locks `c` out of waking for a delete or a reset, until the returned guard ends or is
    /// dropped. `delete`, a delete's claim and the name its storage is kept under: its row is the
    /// claim's, and on a fleet out of other nodes' lookups.
    async fn lock_out(&self, c: &SearchCluster, delete: Option<(&str, Option<&str>)>) -> Result<LockOut> {
        let control = self.arc_for_operation()?;
        // From here a wake can't open it, and a loaded (or waking) instance checks against an
        // unguessable secret.
        let _g = self.specs.lock().await;
        self.wakes.set_deleting(&c.name, true);
        let mut lock = LockOut { control, name: c.name.clone(), hidden: None, ended: false };
        if let Some((claim, kept)) = delete {
            lock.hidden = Some((c.id.clone(), claim.to_string()));
            // Other nodes' lookups no longer find it (none can wake it: this node holds its lease
            // while the delete runs here). A node alone keeps it in sight, so a crash hides nothing.
            if !self.store.hide(&c.id, claim, kept, self.cfg.claim_clock.now().unix(), self.cluster_leases().is_some()).await? {
                return Err(ControlError::NotFound(format!("no search cluster {}", c.id)));
            }
        }
        self.apply_spec(&c.name).await;
        Ok(lock)
    }

    /// [`Control::arc`] for an operation that must outlive its request.
    fn arc_for_operation(&self) -> Result<Arc<Control>> {
        self.arc().ok_or_else(|| ControlError::Unavailable("the node is shutting down".into()))
    }

    /// Carries out the reset `c` has waiting in the store alone (the engine can't load it), as
    /// its owner: on a fleet it claims `c` first, as a load does, so the reset's writes are its
    /// owner's and fenced against an older one's.
    async fn complete_reset_in_store(&self, c: &SearchCluster) -> anyhow::Result<()> {
        if self.cluster_leases().is_some() {
            self.data.claim_next(&c.name).await?;
        }
        let r = self.data.load_cluster(&c.name).await.map(drop);
        self.data.release_cluster(&c.name);
        r
    }

    /// Carries out a reset `c` has waiting ([`Control::reset`] after a load that failed) before
    /// its storage is copied or reset again: a branch of it, its copy kept when it is deleted.
    async fn finish_pending_reset(&self, c: &SearchCluster) -> Result<()> {
        if !self.data.reset_pending(&c.name).await? {
            return Ok(());
        }
        self.node.open(spec_for(c)).await.map_err(|e| ControlError::Unavailable(format!("{} has a reset to complete and couldn't load: {e}", c.name)))?;
        Ok(())
    }

    fn check_window(&self, p: &SearchCluster, at: i64, now: i64) -> Result<()> {
        if at > now + 1 {
            return Err(ControlError::Invalid("that point in time is in the future".into()));
        }
        let window = self.window_s(p);
        if window == 0 {
            return Err(ControlError::Invalid(format!("{} keeps no history (history_s 0): it has no earlier moment to branch or reset to", p.name)));
        }
        self.register_window(p);
        let oldest = self.restorable_from(p, now).unwrap_or(now);
        if at < oldest {
            return Err(ControlError::Invalid(format!("outside the history window: the earliest moment {} can be branched or reset to is {oldest}", p.name)));
        }
        Ok(())
    }

    /// The earliest moment `c` can be branched or reset to (Unix seconds; `None`: it keeps no
    /// history): its window back from `now`, not before it was made or restored, nor before its
    /// window last grew less the window it had then (`history_from`: what that one pruned stays
    /// gone). The store's own floor is checked again as a reset runs.
    pub fn restorable_from(&self, c: &SearchCluster, now: i64) -> Option<i64> {
        let window = self.window_s(c);
        (window > 0).then(|| (now - window).max(c.created_at).max(c.restored_at.unwrap_or(0)).max(c.history_from.unwrap_or(0)))
    }

    /// Changes settings. Credentials, limits (`max_in_flight` included) and the idle timeout
    /// apply at once, also to a cluster that is waking up. A new flavor (dialect) or
    /// `destructive_requires_name` default needs a reload: the cluster is unloaded now if no
    /// request runs, or as soon as none does; until then it keeps its current ones. Making the
    /// cluster always-on past the owner's `caps.always_on` is refused (409).
    pub async fn update(&self, id: &str, o: ClusterOptions, caps: Caps) -> Result<SearchCluster> {
        let new_cap = o.spend_cap_usd.is_some();
        self.check_history(&o)?;
        let c = self
            .update_with(id, caps, move |c| {
                // A branch is never protected (one from before the mark may be: it can be opened).
                if c.parent_id.is_some() && o.protected == Some(true) {
                    return Err(ControlError::Invalid(format!("protected: {} is a branch, and a branch is never protected", c.name)));
                }
                let was = self.window_s(c);
                *c = Self::apply(c.clone(), o)?;
                // A longer window keeps more from now on; what the shorter one pruned stays gone.
                if self.window_s(c) > was {
                    let floor = (now_ms() - was * 1000 + 999).div_euclid(1000);
                    c.history_from = Some(c.history_from.map_or(floor, |f| f.max(floor)));
                }
                Ok(())
            })
            .await?;
        if !new_cap {
            return Ok(c);
        }
        // A new cap applies at once: lifted by one above this month's cost, reached by one below.
        self.recheck_spend_cap(c).await
    }

    /// Changes cluster `id` with `f`, which reads and writes the row as it stands under the
    /// settings lock (a read-modify-write no concurrent update is lost to), then saves and
    /// applies it as [`Control::update`] does.
    pub async fn update_with(&self, id: &str, caps: Caps, f: impl FnOnce(&mut SearchCluster) -> Result<()>) -> Result<SearchCluster> {
        let c = {
            let _g = self.specs.lock().await;
            let mut c = self.get(id).await?;
            f(&mut c)?;
            self.check(&c)?;
            self.save(&c, caps).await?;
            self.apply_spec(&c.name).await;
            c
        };
        self.settle(&c.name).await;
        if self.reloads.lock().contains(&c.name) && self.try_reload(&c.name).await {
            self.reloads.lock().remove(&c.name);
        }
        self.open_always_on(&c).await;
        Ok(c)
    }

    /// A new password. Requests with the old one fail from now on, loaded, waking or not (on a
    /// fleet this runs on the cluster's owner).
    pub async fn rotate_password(&self, id: &str) -> Result<SearchCluster> {
        let _p = self.passwords.lock().await;
        self.rotate_password_to(id, None, random_string(32)).await
    }

    /// Sets the cluster's admin password to `password`, only if it's still `expect` (when given):
    /// a store into roll secrets rotates to the password it checked, and a rotation that landed
    /// since it read the cluster is a conflict, never overwritten.
    async fn rotate_password_to(&self, id: &str, expect: Option<&str>, password: String) -> Result<SearchCluster> {
        let c = {
            let _g = self.specs.lock().await;
            let mut c = self.get(id).await?;
            if expect.is_some_and(|e| e != c.password) {
                return Err(ControlError::Conflict(format!("{}'s password was rotated meanwhile: nothing was changed; try again", c.name)));
            }
            c.password = password;
            c.password_rotated_at = Some(now());
            self.save(&c, Caps::NONE).await?;
            self.apply_spec(&c.name).await;
            c
        };
        self.settle(&c.name).await;
        Ok(c)
    }

    /// `POST …/password` with `secret`: the cluster's admin password kept in roll secrets, as
    /// `who` writes it there, and shown to nobody. Checked first, so a store roll secrets would
    /// refuse (or turn into a change request) rotates nothing; then rotated (unless `rotate` is
    /// false: the retry of a store that failed after its rotation), then written at the version
    /// the check read. A write that fails after the rotation keeps the new password (search
    /// holds it sealed) and says how to store it again without rotating.
    pub async fn store_password(&self, id: &str, who: &crate::secret_refs::Who, to: &crate::secret_refs::StoreTo, rotate: bool) -> Result<(SearchCluster, i64)> {
        let _p = self.passwords.lock().await;
        let c = self.get(id).await?;
        if c.parent_id.is_some() {
            return Err(ControlError::Invalid(format!("{} is a branch: its password isn't kept in roll secrets (keep its parent's)", c.name)));
        }
        let (holder, secrets) = self.secret_refs.holder(&c.id, "").await.map_err(ControlError::Invalid)?;
        // The password to keep, checked by roll secrets as it is (its rules judge the real value).
        let value = if rotate { random_string(32) } else { c.password.clone() };
        let target = secrets.store_target(who, &holder, to, &crate::secret_refs::Revealed::new(value.clone())).await.map_err(ControlError::from)?;
        let c = if rotate { self.rotate_password_to(&c.id, Some(&c.password), value).await? } else { c };
        let value = crate::secret_refs::Revealed::new(c.password.clone());
        match secrets.store(who, &holder, to, &target, value).await {
            Ok(version) => {
                // Another rotation (a plain one, or a second store) may have landed between this
                // one and its store: then the secret holds a password that no longer works.
                if self.get(&c.id).await?.password != c.password {
                    return Err(ControlError::Conflict(format!(
                        "{}'s password was rotated again while it was being stored: store it again without rotating (\"rotate\": false)",
                        c.name
                    )));
                }
                Ok((c, version))
            }
            Err(e) if rotate => {
                let why = e.message().to_string();
                Err(ControlError::Conflict(format!(
                    "{}'s password was rotated, but storing it in roll secrets failed: {why}. Store it again without rotating: the same request with \"rotate\": false",
                    c.name
                )))
            }
            Err(e) => Err(ControlError::from(e)),
        }
    }

    /// Applies the catalog's description of `name` to its loaded instance, if any. Call with
    /// `specs` held (or through [`Self::apply_spec_now`]).
    ///
    /// What a reload would change stays as loaded (the dialect and the
    /// `destructive_requires_name` default are fixed when the cluster opens), so node-level
    /// answers keep matching the cluster; a reload is scheduled instead. A cluster that is
    /// being deleted, or is gone, gets an unguessable secret, and a gone one is evicted.
    async fn apply_spec(&self, name: &str) {
        let Some(l) = self.node.get_loaded(name) else {
            // A load in progress past its own catalog re-read takes this as it publishes (the
            // node parks it); with no load under way the node ignores it.
            if self.wakes.is_loading(name)
                && !self.wakes.is_deleting(name)
                && let Ok(Some(row)) = self.store.by_name(name).await
            {
                self.node.update_spec(spec_for(&row));
            }
            return;
        };
        let row = if self.wakes.is_deleting(name) {
            None
        } else {
            match self.store.by_name(name).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(cluster = name, error = %e, "reading a search cluster failed");
                    return;
                }
            }
        };
        match row {
            Some(row) => {
                let (spec, reload) = live_spec(spec_for(&row), &l);
                self.node.update_spec(spec);
                if reload {
                    self.schedule_reload(name);
                }
            }
            None => {
                self.node.update_spec(locked_spec(&l.spec()));
                if !self.wakes.is_deleting(name) {
                    self.schedule_reload(name);
                }
            }
        }
    }

    pub(crate) async fn apply_spec_now(&self, name: &str) {
        let _g = self.specs.lock().await;
        self.apply_spec(name).await;
    }

    /// Runs when a cluster has loaded (from the node's load hook): its instance was built from
    /// the description the waking request looked up, which a change may have overtaken.
    pub(crate) async fn reconcile(self: Arc<Self>, name: String, id: String, token: Option<u64>) {
        // The node publishes the instance right after the hook; give up if it unloads first.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut spins = 0u32;
        while self.node.get_loaded(&name).is_none() && self.meter.is_loaded(&id) && Instant::now() < deadline {
            if spins < 64 {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            spins += 1;
        }
        self.apply_spec_now(&name).await;
        if let Some(t) = token {
            self.wakes.finish(&name, t);
        }
        tokio::spawn(self.clone().clean_on_load(id.clone()));
        // After a deployment-key rotation, what the cluster keeps sealed moves onto the new key
        // on the node holding its lease (`crate::reseal`): now that the instance is published and
        // serving, so the request that woke it never waits for the walk.
        let published = self.node.get_loaded(&name).filter(|l| crate::meter::id_of(&l.cluster) == id).map(|l| l.cluster.clone());
        if let Some(cluster) = published {
            self.reseal_loaded(&cluster).await;
        }
    }

    /// What a crash left of a reset of cluster `id` (its mark), removed by its owner as it loads:
    /// a cluster that stays loaded (always-on, busy) never lets the purge sweep take its lease.
    /// Under its operation, as a reset; a reset running here (its operation held) is left alone.
    ///
    /// Only a mark older than [`RESET_STALE_MS`], as the sweep: a younger one may be a reset still
    /// running on a node that lost the lease mid-way, whose copies this would delete under it. It
    /// waits for the next load, the next reset or the sweep.
    async fn clean_on_load(self: Arc<Self>, id: String) {
        let Ok(Some((started, undo))) = self.store.reset_marker(&id).await else { return };
        if started >= now_ms() - RESET_STALE_MS {
            return;
        }
        let Ok(Some(c)) = self.store.get(&id).await else { return };
        let Ok(_op) = self.operation(&c, true, "clean-up") else { return };
        if let Err(e) = self.clean_reset(&id, started, undo.as_deref()).await {
            tracing::warn!(cluster = c.name, error = %e, "removing what an unfinished reset left failed; the sweep retries");
        }
    }

    /// Waits until no wake that may have read `name`'s previous description is still on its
    /// way (see [`crate::wake`]), then applies the current one.
    async fn settle(&self, name: &str) {
        let start = Instant::now();
        loop {
            let waiting = (self.wakes.is_loading(name) && start.elapsed() < LOAD_WAIT)
                || (self.wakes.looked_up_near(name, start) && start.elapsed() < crate::wake::LOOKUP_GRACE);
            if !waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        self.apply_spec_now(name).await;
    }

    fn schedule_reload(&self, name: &str) {
        if !self.reloads.lock().insert(name.to_string()) || self.reloader.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(me) = self.me.get().cloned() else { return };
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                let Some(c) = me.upgrade() else { return };
                let names: Vec<String> = c.reloads.lock().iter().cloned().collect();
                for name in names {
                    if c.try_reload(&name).await {
                        c.reloads.lock().remove(&name);
                    }
                }
                let reloads = c.reloads.lock();
                if reloads.is_empty() {
                    c.reloader.store(false, Ordering::SeqCst);
                    return;
                }
            }
        });
    }

    /// One attempt at a scheduled reload; `true` when nothing is left to do.
    async fn try_reload(&self, name: &str) -> bool {
        if self.wakes.is_deleting(name) {
            // The delete unloads it.
            return true;
        }
        let Some(l) = self.node.get_loaded(name) else {
            // Asleep: the next wake reads the catalog (a wake in progress is reconciled).
            return !self.wakes.is_loading(name);
        };
        let row = match self.store.by_name(name).await {
            Ok(r) => r,
            Err(_) => return false,
        };
        let needed = row.as_ref().is_none_or(|r| live_spec(spec_for(r), &l).1);
        drop(l);
        if !needed {
            return true;
        }
        if !self.node.unload(name).await {
            return false;
        }
        // An always-on cluster comes straight back with its new settings.
        if let Some(row) = row {
            self.open_always_on(&row).await;
        }
        true
    }

    /// Unloads `name`, waiting up to `wait` for its running requests and for a load in progress.
    async fn unload_retrying(&self, name: &str, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            if self.node.get_loaded(name).is_none() && !self.wakes.is_loading(name) {
                return true;
            }
            if self.node.get_loaded(name).is_some() && self.node.unload(name).await {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Deletes a cluster: it leaves lists and lookups and stops answering at once, and its name
    /// is free for its own tenant, held from others for [`crate::store::NAME_HELD_S`]. With a retention window (`deleted_retention`) its storage is kept until the
    /// window ends, for [`Self::restore`]; without one, it goes now. Branches keep working:
    /// segments they share are deleted by garbage collection only once nothing references them.
    ///
    /// It runs on a task of its own, so a request that goes away doesn't stop it halfway; a
    /// reset or a branch of it running is a 409.
    pub async fn delete(&self, id: &str) -> Result<()> {
        let me = self.arc_for_operation()?;
        let id = id.to_string();
        tokio::spawn(async move { me.delete_run(&id).await }).await.map_err(|e| ControlError::Internal(anyhow::anyhow!("the delete stopped: {e}")))?
    }

    async fn delete_run(&self, id: &str) -> Result<()> {
        let c = self.get(id).await?;
        let _op = self.operation(&c, true, "delete")?;
        // What its roll Postgres links reported goes with it.
        self.postgres.forget_cluster(&c.id);
        // Kept for restoring, its storage is copied: what it holds, a reset waiting included. One
        // whose reset can't be carried out is kept as it is, the reset given up.
        if !self.cfg.deleted_retention.is_zero()
            && let Err(e) = self.finish_pending_reset(&c).await
            // A cluster the engine can't load: the store carries its reset out on its own.
            && let Err(e) = self.complete_reset_in_store(&c).await.map_err(|e2| format!("{e}; and without the engine: {e2}"))
        {
            // Half applied, giving it up would keep (and restore) a mix of both: retry until the
            // load can complete it.
            if self.data.reset_started(&c.name).await? {
                return Err(ControlError::Unavailable(format!("{} has a reset half applied that couldn't be completed; retry the delete: {e}", c.name)));
            }
            tracing::warn!(cluster = c.name, error = %e, "a deleted cluster's pending reset couldn't be carried out; it is kept as it was");
            self.data.cancel_reset(&c.name, "the cluster was deleted").await?;
        }
        let claim = random_string(16);
        let since = self.cfg.claim_clock.now();
        let kept = (!self.cfg.deleted_retention.is_zero()).then(|| kept_name(&c.id));
        let lock = self.lock_out(&c, Some((&claim, kept.as_deref()))).await?;
        let held = self.held(&c.id, &claim, since);
        let r = self.delete_inner(&c, &held, &claim, kept.as_deref()).await;
        let _g = self.specs.lock().await;
        lock.end();
        match &r {
            Ok(cleared) => {
                self.wakes.forget(&c.name);
                // Free from here, once this node would let a new cluster with the name load.
                if *cleared {
                    held.let_go(true).await;
                }
            }
            // Still there: give it its credentials back.
            Err(_) => {
                self.show(&c.id, &claim, &c.name, false).await;
                self.apply_spec(&c.name).await;
                self.revived(&c.id);
            }
        }
        r.map(drop)
    }

    /// Shows cluster `id` again, whose delete didn't get to counting, if `claim` still has it.
    /// `noted`: nobody heard that the delete stopped, so the cluster says it.
    async fn show(&self, id: &str, claim: &str, name: &str, noted: bool) -> bool {
        self.store.show(id, claim, self.cfg.claim_clock.now().unix(), noted).await.unwrap_or_else(|e| {
            tracing::warn!(cluster = name, error = %e, "showing a search cluster again after its delete stopped failed; tried again later");
            false
        })
    }

    /// Whether nothing is left under the cluster's name, which its row reserves until the claim is
    /// let go.
    async fn delete_inner(&self, c: &SearchCluster, held: &Held<'_>, claim: &str, kept: Option<&str>) -> Result<bool> {
        // A wake that read the catalog before the delete finishes loading (and is locked out by
        // its reconcile) before the cluster is unloaded; running requests are waited for.
        self.settle(&c.name).await;
        if !self.unload_retrying(&c.name, Duration::from_secs(30)).await {
            return Err(ControlError::Conflict(format!("cluster {} has requests running; retry", c.name)));
        }
        // Its audit entries still waiting are written now; the stored ones go with its storage
        // (or move with its kept copy, and back on a restore).
        self.node.audit.forget(&c.name).await;
        // So are its requests and observations not handed on yet: they are keyed by its id, so
        // a cluster that takes the name next never sees them, and nothing bills them now.
        self.node.forget_cluster(&c.id);
        let cleared = self.mark_and_clear(c, held, claim, kept).await?;
        // Its lease goes for good: the next cluster with this name starts from nothing.
        if let Some(l) = self.cluster_leases() {
            l.cluster().retire(&crate::cluster::key(&c.name));
        }
        self.refreshed.lock().remove(&c.id);
        self.reloads.lock().remove(&c.name);
        Ok(cleared)
    }

    /// Moves a deleted cluster's storage to a name of its own (a branch: new commit points that
    /// name the same segments, pins and state; nothing is copied), then flips its catalog row
    /// to deleted, then removes the commit points under the name. The flip is the commit point:
    /// before it the cluster is still there (and the copy is removed), after it the cluster is
    /// deleted. The row reserves the name, under a claim, until what is stored under it is gone, so
    /// nothing made or restored under it, on whichever node, goes with it. With no `kept` there's no
    /// copy, and the purge follows the flip at once. `false` when something is left, for
    /// [`Self::clear_left_names`] or the next purge.
    async fn mark_and_clear(&self, c: &SearchCluster, held: &Held<'_>, claim: &str, kept: Option<&str>) -> Result<bool> {
        let what = format!("deleting {}", c.name);
        // Unloading it may have taken minutes.
        if !held.renew().await? {
            return Err(gave_up(&what, Lapsed.into()));
        }
        if let Some(kept) = kept
            && self.data.cluster_exists(&c.name).await?
            && let Err(e) = held.run(self.data.branch_while(&c.name, kept, None, false, &held.still())).await
        {
            self.drop_copy(&c.name, kept).await;
            return Err(gave_up(&what, e));
        }
        let at = self.cfg.claim_clock.now().unix();
        let purge_at = at + self.cfg.deleted_retention.as_secs() as i64;
        if !self.store.mark_deleted(&c.id, kept.unwrap_or(&c.name), claim, at, purge_at).await? {
            // Shown again meanwhile: the copy is nobody's.
            if let Some(kept) = kept {
                self.drop_copy(&c.name, kept).await;
            }
            return Err(gave_up(&what, Lapsed.into()));
        }
        let cleared = match kept {
            Some(kept) => self.clear_name(held, &c.name, kept).await.map(|()| true).map_err(ControlError::Internal),
            None => self.purge_claimed(held, claim, at).await,
        };
        match cleared {
            Ok(true) => return Ok(true),
            // The cluster is deleted; what is left only blocks the name until it's removed.
            Ok(false) => tracing::warn!(cluster = c.name, "something of a deleted search cluster is left; tried again later, the name stays taken until then"),
            Err(e) => tracing::warn!(cluster = c.name, kept, error = %e, "removing what a deleted search cluster left under its name failed; tried again later, the name stays taken until then"),
        }
        held.let_go(false).await;
        Ok(false)
    }

    /// Removes the copy a delete of cluster `name` made and that isn't its kept one.
    async fn drop_copy(&self, name: &str, kept: &str) {
        if let Err(e) = self.data.delete_cluster(kept).await {
            tracing::warn!(cluster = name, kept, error = %e, "removing the copy of a search cluster whose delete stopped failed");
        }
    }

    /// Settles what is hidden though nobody works on it any more (its node died): a branch that
    /// wasn't finished goes, with what it copied; a cluster whose delete stopped before it counted
    /// has lost nothing yet and is shown again, as it was. How many.
    pub async fn sweep_hidden(&self) -> Result<usize> {
        self.store.stamp_hidden(self.cfg.claim_clock.now().unix()).await?;
        let mut settled = 0;
        for (c, stored_as) in self.store.left_hidden(self.stale_claims()).await? {
            match self.settle_hidden(&c, stored_as.as_deref()).await {
                Ok(done) => settled += usize::from(done),
                Err(e) => tracing::warn!(cluster = c.name, error = %e, "settling a hidden search cluster failed; tried again later"),
            }
        }
        Ok(settled)
    }

    async fn settle_hidden(&self, c: &SearchCluster, stored_as: Option<&str>) -> Result<bool> {
        let claim = random_string(16);
        let since = self.cfg.claim_clock.now();
        if stored_as == Some(c.name.as_str()) {
            return Ok(self.store.claim_hidden(&c.id, &claim, since.unix(), self.stale_claims()).await? && self.unmake(&self.held(&c.id, &claim, since), &c.name, &claim, Left::Copied).await);
        }
        // A delete runs on the node that has the cluster's lease: one that still has it isn't done,
        // an older server's too, which has no claim.
        let Ok(_op) = self.operation(c, true, "clean-up") else { return Ok(false) };
        let _lease = match self.cluster_leases() {
            Some(l) => match l.cluster().lease(&crate::cluster::key(&c.name)).await {
                Ok(Some(g)) => Some(g),
                _ => return Ok(false),
            },
            None => None,
        };
        if !self.store.claim_hidden(&c.id, &claim, since.unix(), self.stale_claims()).await? {
            return Ok(false);
        }
        // Its row says it isn't deleted, so nothing is kept for it: this is half a copy.
        if let Some(kept) = stored_as
            && let Err(e) = self.held(&c.id, &claim, since).clear(&self.data, kept).await
        {
            tracing::warn!(cluster = c.name, kept, error = %e, "removing the copy of a search cluster whose delete stopped failed");
        }
        if !self.show(&c.id, &claim, &c.name, true).await {
            return Ok(false);
        }
        self.apply_spec_now(&c.name).await;
        self.revived(&c.id);
        Ok(true)
    }

    /// Clears `name`, which deleted cluster `held` still reserves: what it stored there before its
    /// delete, or a failed restore's copy. Audit entries go to its kept copy, `kept`.
    async fn clear_name(&self, held: &Held<'_>, name: &str, kept: &str) -> anyhow::Result<()> {
        held.run(self.data.move_audit_while(name, kept, &held.still())).await?;
        held.clear(&self.data, name).await
    }

    /// Clears the names deleted clusters still reserve though nobody works on them (the node that
    /// deleted or restored them died, or storage failed), so they can be used again. How many.
    pub async fn clear_left_names(&self) -> Result<usize> {
        let mut cleared = 0;
        for id in self.store.left_names(self.stale_claims()).await? {
            cleared += usize::from(self.clear_left_name(&id).await?);
        }
        Ok(cleared)
    }

    /// [`Self::clear_left_names`] for one; `false` when somebody else has it, or it failed.
    async fn clear_left_name(&self, id: &str) -> Result<bool> {
        let claim = random_string(16);
        let since = self.cfg.claim_clock.now();
        let crate::store::Claim::Claimed { reserved } = self.store.claim_deleted(id, &claim, None, since.unix(), self.stale_claims()).await? else { return Ok(false) };
        let held = self.held(id, &claim, since);
        let r = match self.store.get_deleted(id).await {
            Ok(Some(d)) if d.stored_as != reserved => self.clear_name(&held, &reserved, &d.stored_as).await,
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = &r {
            tracing::warn!(cluster = id, storage = reserved, error = %e, "clearing the name of a deleted search cluster failed; tried again later");
        }
        held.let_go(r.is_ok()).await;
        Ok(r.is_ok())
    }

    /// Deleted clusters kept for restoring (of `owner` only, when given), newest first.
    pub async fn list_deleted(&self, owner: Option<&str>) -> Result<Vec<DeletedCluster>> {
        Ok(self.store.list_deleted(owner).await?)
    }

    /// The deleted cluster `id`, while it can be restored.
    pub async fn get_deleted(&self, id: &str) -> Result<DeletedCluster> {
        match self.store.get_deleted(id).await? {
            Some(d) if d.purge_at > now() => Ok(d),
            _ => Err(ControlError::NotFound(format!("no deleted search cluster {id}"))),
        }
    }

    /// Brings deleted cluster `id` back as it was (data, settings, owner, credentials), under
    /// its own name or `name`. Its storage moves back by a branch of the kept copy. The catalog
    /// claim makes it exclusive with a purge (and another restore) on any node, and reserves
    /// the name for the restore's duration.
    ///
    /// Under another name the password and API keys stay; clients use the new name as the
    /// Basic auth user, in an API key's id (`<key id>@<name>`) and as the host label.
    pub async fn restore(&self, id: &str, name: Option<&str>, caps: Caps) -> Result<SearchCluster> {
        let d = self.get_deleted(id).await?;
        let target = name.unwrap_or(&d.cluster.name).to_string();
        if !valid_name(&target) {
            return Err(ControlError::Invalid("name: 1-63 lowercase letters, digits or '-', starting with a letter and not ending with '-'".into()));
        }
        let taken = || ControlError::Conflict(format!("{NOT_FREE}: restore it under another with {{\"name\": \"…\"}}"));
        if self.store.by_name(&target).await?.is_some() || self.wakes.is_deleting(&target) {
            return Err(taken());
        }
        let id = d.cluster.id.as_str();
        // The claim frees whatever other name the row has, so that is cleared first.
        if d.reserved != d.stored_as && d.reserved != target {
            self.clear_left_name(id).await?;
        }
        let claim = random_string(16);
        let since = self.cfg.claim_clock.now();
        let reserved = match self.store.claim_deleted(id, &claim, Some(&target), since.unix(), self.stale_claims()).await? {
            crate::store::Claim::Claimed { reserved } => reserved,
            crate::store::Claim::Taken => return Err(taken()),
            crate::store::Claim::Busy => return Err(ControlError::Conflict(format!("deleted search cluster {id} is still being deleted, restored or purged; retry"))),
            crate::store::Claim::Gone => return Err(ControlError::NotFound(format!("no deleted search cluster {id}"))),
        };
        let held = self.held(id, &claim, since);
        // Until it's looked at, and cleared: what an earlier try left there must not end up under a
        // name that is free.
        let mut left = if reserved == target { Left::Unknown } else { Left::Nothing };
        let e = match self.restore_claimed(&held, &target, &reserved, &claim, caps, &mut left).await {
            Ok(c) => return Ok(c),
            Err(e) => e,
        };
        // What it copied goes, while the claim is ours. After a lost claim the storage there is
        // the next one's to clear, or a live cluster's.
        let cleared = match left {
            Left::Nothing => true,
            Left::Copied => held.clear(&self.data, &target).await.inspect_err(|e| tracing::warn!(cluster = id, storage = target, error = %e, "what a failed restore copied is left; cleared later")).is_ok(),
            Left::Unknown => false,
        };
        held.let_go(cleared).await;
        Err(e)
    }

    /// Claims made before this moment (Unix seconds) may be taken over.
    fn stale_claims(&self) -> i64 {
        self.cfg.claim_clock.now().unix() - self.cfg.claim_ttl.as_secs() as i64
    }

    fn held<'a>(&'a self, id: &'a str, claim: &'a str, since: Moment) -> Held<'a> {
        Held::new(&self.store, &self.cfg.claim_clock, id, claim, self.cfg.claim_ttl, since)
    }

    /// The restore itself, under a claim. `left`: what is under `target` when it fails.
    async fn restore_claimed(&self, held: &Held<'_>, target: &str, reserved: &str, claim: &str, caps: Caps, left: &mut Left) -> Result<SearchCluster> {
        let gave_up = |e: anyhow::Error| gave_up(&format!("bringing search cluster {target} back"), e);
        // As it is under the claim: it may have been restored and deleted again since it was read.
        let id = held.id;
        let Some(d) = self.store.get_deleted(id).await? else { return Err(ControlError::NotFound(format!("no deleted search cluster {id}"))) };
        // Storage under the reserved name can only be what this cluster had before its delete, or an
        // earlier, crashed restore's copy: the name was this row's since then.
        if reserved == target {
            self.clear_name(held, target, &d.stored_as).await.map_err(gave_up)?;
            *left = Left::Nothing;
        } else if self.data.cluster_exists(target).await? {
            tracing::warn!(cluster = target, "a deleted search cluster can't have this name: object storage already holds data under it");
            return Err(ControlError::Conflict(format!("{NOT_FREE}: restore it under another with {{\"name\": \"…\"}}")));
        }
        let had_data = self.data.cluster_exists(&d.stored_as).await?;
        if had_data {
            *left = Left::Copied;
            // Another history than the cluster had: what followed it must not take the restored
            // one for a newer write of the same history (its epochs start over).
            held.run(self.data.branch_while(&d.stored_as, target, None, true, &held.still())).await.map_err(|e| {
                // A write it dropped may still arrive after a clearing, so the claim lapses first,
                // and whoever comes then clears it.
                if e.is::<Lapsed>() {
                    *left = Left::Unknown;
                }
                gave_up(e)
            })?;
        }
        // An error may come after the row went live: what's stored is the live cluster's then.
        let before = std::mem::replace(left, Left::Unknown);
        match self.store.finish_restore(id, claim, now(), caps).await? {
            Ok(true) => {}
            // Whoever took the claim over clears the copy, or made it live.
            Ok(false) => return Err(gave_up(Lapsed.into())),
            Err(o) => {
                // The owner is at a cap: the cluster stays deleted (its kept copy is untouched).
                *left = before;
                return Err(over(o));
            }
        }
        self.revived(&d.cluster.id);
        // Credentials revoked while it was deleted, before anything else (the sweep retries a
        // failure).
        self.apply_revokes(&d.cluster.id).await;
        if let Err(e) = self.data.move_audit(&d.stored_as, target).await {
            tracing::warn!(cluster = target, kept = d.stored_as, error = %e, "moving a restored search cluster's audit entries back failed");
        }
        if had_data && let Err(e) = self.data.delete_cluster(&d.stored_as).await {
            tracing::warn!(cluster = target, kept = d.stored_as, error = %e, "removing a restored search cluster's kept copy failed");
        }
        let c = self.get(&d.cluster.id).await?;
        if let Err(e) = self.refresh_stats(&c.id, now_ms()).await {
            tracing::warn!(cluster = c.name, error = %e, "reading a restored search cluster's figures failed");
            self.meter.mark_dirty(&c.id);
        }
        self.open_always_on(&c).await;
        self.get(&c.id).await
    }

    /// Purges the deleted clusters whose window ended by `now` (Unix seconds): their kept
    /// storage goes the way a delete without a window removes it (`search_store::Store::delete_cluster`:
    /// commit points, state and pins; segments only once no branch references them, by garbage
    /// collection), then their rows. Each is claimed first, so a restore or another node's purge
    /// never runs on it at the same time. Returns how many were purged.
    pub async fn purge_deleted(&self, now: i64) -> Result<usize> {
        let mut purged = 0;
        for d in self.store.due_purges(now).await? {
            if self.purge_one(&d.cluster.id, now).await? {
                purged += 1;
            }
        }
        Ok(purged)
    }

    /// Purges deleted cluster `id`; `false` when it isn't due (any more), another restore or purge
    /// has it, or a step failed and it's retried later.
    async fn purge_one(&self, id: &str, now: i64) -> Result<bool> {
        let claim = random_string(16);
        let since = self.cfg.claim_clock.now();
        match self.store.claim_deleted(id, &claim, None, since.unix(), self.stale_claims()).await? {
            crate::store::Claim::Claimed { .. } => {}
            _ => return Ok(false),
        }
        let held = self.held(id, &claim, since);
        let purged = self.purge_claimed(&held, &claim, now).await;
        if !matches!(purged, Ok(true)) {
            held.let_go(false).await;
        }
        purged
    }

    async fn purge_claimed(&self, held: &Held<'_>, claim: &str, now: i64) -> Result<bool> {
        // As it is under the claim: it may have been restored and deleted again since it was
        // listed, and a restore may have reserved another name.
        let id = held.id;
        let Some(d) = self.store.get_deleted(id).await?.filter(|d| d.purge_at <= now) else { return Ok(false) };
        // A crashed restore's reserved name may hold a copy of the kept storage (see
        // `restore_claimed`).
        let mut names = vec![&d.stored_as];
        if d.reserved != d.stored_as {
            names.push(&d.reserved);
        }
        let mut ok = true;
        for n in names {
            if let Err(e) = held.clear(&self.data, n).await {
                tracing::warn!(cluster = id, storage = n, error = %e, "purging a deleted search cluster failed; retried later");
                ok = false;
            }
        }
        // Its remotes' keys roll made are revoked first: a purge that can't is retried.
        if ok && let Err(e) = self.revoke_remote_keys_of(id).await {
            tracing::warn!(cluster = id, error = %e, "revoking a purged search cluster's remote keys failed; retried later");
            ok = false;
        }
        if !ok || !self.store.finish_purge(id, claim).await? {
            return Ok(false);
        }
        if let Some(f) = self.on_purged.get() {
            f(id);
        }
        Ok(true)
    }

    /// Deletes the live clusters whose `expires_at` passed by `now` (reset undo copies,
    /// [`Control::reset_at`]) as a delete through the API does: kept for restoring for the
    /// deleted-cluster window. On a fleet each is deleted under its lease, taken here; one
    /// loaded on another node is left for a later pass. Returns how many were deleted.
    pub async fn delete_expired(&self, now: i64) -> Result<usize> {
        let mut deleted = 0;
        let mut after: Option<(i64, String)> = None;
        loop {
            let page = self.store.expired(now, after.as_ref().map(|(t, id)| (*t, id.as_str()))).await?;
            let Some(last) = page.last() else { break };
            after = Some((last.expires_at.unwrap_or(now), last.id.clone()));
            for c in page {
            let _lease = match self.cluster_leases() {
                Some(l) => match l.cluster().lease(&crate::cluster::key(&c.name)).await {
                    Ok(Some(g)) => Some(g),
                    Ok(None) => continue,
                    Err(e) => {
                        tracing::warn!(cluster = c.name, error = %e, "taking an expired search cluster's lease failed");
                        continue;
                    }
                },
                None => None,
            };
            match self.delete(&c.id).await {
                Ok(()) => deleted += 1,
                Err(e) => tracing::warn!(cluster = c.name, error = %e, "deleting an expired search cluster failed; retried later"),
            }
            }
        }
        Ok(deleted)
    }

    /// [`Control::refresh_history_windows`] every [`Control::history_refresh`] on every node, whatever
    /// singletons it holds: its owners prune by the fleet's window, and its record stays fresh.
    fn start_history_refresh(&self) {
        let Some(me) = self.me.get().cloned() else { return };
        tokio::spawn(async move {
            loop {
                let Some(every) = me.upgrade().map(|c| c.history_refresh()) else { return };
                tokio::time::sleep(every).await;
                let Some(c) = me.upgrade() else { return };
                c.refresh_history_windows().await;
            }
        });
    }

    /// [`Self::purge_deleted`] every `purge_interval`, on one node of a fleet at a time
    /// (`singleton:search-purge`), as garbage collection is placed.
    fn start_purges(&self) {
        let (Some(me), Some(every)) = (self.me.get().cloned(), self.cfg.purge_interval) else { return };
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(c) = me.upgrade() else { return };
                if let Some(cl) = c.cluster_leases().map(|l| l.cluster().clone())
                    && !tokio::task::spawn_blocking(move || cl.singleton("search-purge")).await.unwrap_or(false)
                {
                    continue;
                }
                match c.purge_deleted(now()).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(purged = n, "purged deleted search clusters"),
                    Err(e) => tracing::warn!(error = %e, "purging deleted search clusters failed"),
                }
                match c.sweep_hidden().await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(settled = n, "settled branches and deletes of search clusters that broke off"),
                    Err(e) => tracing::warn!(error = %e, "settling branches and deletes of search clusters that broke off failed"),
                }
                match c.clear_left_names().await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(cleared = n, "cleared the names of deleted search clusters"),
                    Err(e) => tracing::warn!(error = %e, "clearing the names of deleted search clusters failed"),
                }
                match c.sweep_resets(now_ms() - RESET_STALE_MS).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(cleaned = n, "removed what unfinished search resets left"),
                    Err(e) => tracing::warn!(error = %e, "removing what unfinished search resets left failed"),
                }
                match c.delete_expired(now()).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(deleted = n, "deleted expired search clusters (reset undo copies)"),
                    Err(e) => tracing::warn!(error = %e, "deleting expired search clusters failed"),
                }
                match c.store.clusters_with_revokes().await {
                    Ok(ids) => {
                        for id in ids {
                            c.apply_revokes(&id).await;
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "listing restored search clusters' revokes failed"),
                }
            }
        });
    }

    /// Test seam: delays every cluster's metadata load, to widen the window of a wake.
    #[doc(hidden)]
    pub fn set_wake_delay(&self, d: Duration) {
        self.wakes.set_delay(d);
    }

    /// Scale to zero now. `false` when requests are running.
    pub async fn unload(&self, id: &str) -> Result<bool> {
        let c = self.get(id).await?;
        if self.node.get_loaded(&c.name).is_none() {
            return Ok(true);
        }
        let unloaded = self.node.unload(&c.name).await;
        if unloaded {
            // Asleep figures come from the commit points the unload just wrote: record them now
            // rather than at the next metering pass, so the cluster's page is right at once.
            if let Err(e) = self.refresh_stats(&c.id, now_ms()).await {
                tracing::warn!(cluster = c.name, error = %e, "refreshing search cluster figures failed");
                self.meter.mark_dirty(&c.id);
            }
        }
        Ok(unloaded)
    }

    /// Where clients connect.
    pub fn connection(&self, c: &SearchCluster) -> Value {
        connection_of(&self.cfg, &c.name)
    }

    /// Loaded or asleep, with live figures when loaded here. On a fleet a cluster's own page
    /// asks its owner (`crate::cluster::on_owner`); a list shows a cluster loaded on another
    /// live node as `loaded` there (`node`), from the catalog (no lease read per cluster).
    pub async fn status(&self, c: &SearchCluster) -> Value {
        let mut v = self.status_of(c).await;
        // What its roll Postgres links are doing, live (`crate::roll_postgres`).
        let links = self.postgres_states(c);
        if !links.is_empty() {
            v["connectors"] = Value::Array(links);
        }
        v
    }

    async fn status_of(&self, c: &SearchCluster) -> Value {
        match self.node.get_loaded(&c.name) {
            Some(l) => {
                let st = l.cluster.state();
                let mut v = json!({
                    "state": "loaded",
                    "in_flight": l.in_flight(),
                    "indices": st.metadata.indices.len(),
                    "cluster_uuid": st.metadata.cluster_uuid,
                });
                // Live documents from shard statistics (no search runs) once every index is
                // open; the metered `docs` lags until the next sample.
                let f = crate::meter::engine_figures(&l.cluster);
                if f.complete_for_display() {
                    v["docs"] = json!(f.docs);
                }
                if let Some(l) = self.cluster_leases() {
                    v["node"] = json!(l.cluster().node_id());
                }
                v
            }
            None => {
                // Loaded on another live node, as it recorded (a node that died is no longer live).
                if let Some(l) = self.cluster_leases()
                    && let Some(n) = c.loaded_on.as_deref()
                    && n != l.cluster().node_id()
                    && l.cluster().nodes().iter().any(|x| x.id == n)
                {
                    return json!({ "state": "loaded", "node": n });
                }
                // A background job (a watch, a transform, ILM, a rollup) wakes it when due.
                match c.wake_at {
                    Some(ms) => json!({ "state": "asleep", "wakes_at": ms.div_euclid(1000) }),
                    None => json!({ "state": "asleep" }),
                }
            }
        }
    }

    // --- REST through the node -------------------------------------------------------------

    /// Sends a request to the cluster as its owner (through authentication and admission, so
    /// limits apply and it wakes the cluster like any client). On a fleet it runs on the node that
    /// owns the cluster: here, or sent there (an in-process caller on any node, as apps' links).
    /// This control plane as an `Arc`, for work that outlives a request (a migration's copies).
    pub(crate) fn arc(&self) -> Option<Arc<Control>> {
        self.me.get()?.upgrade()
    }

    /// Billable work at the cluster's spend cap (a search, a write that isn't a delete) is refused
    /// with 429 by the node, before it wakes, as a client's request is (`crate::spend`); what only
    /// manages the cluster goes through [`Control::call_unbilled`] instead.
    pub(crate) async fn call(&self, c: &SearchCluster, req: EsRequest) -> EsResponse {
        self.call_any(c, req, false).await
    }

    pub(crate) async fn call_any(&self, c: &SearchCluster, mut req: EsRequest, unbilled: bool) -> EsResponse {
        // Who wrote a repository's references is said only by `put_repository`, never by a
        // request relayed here (the console's headers are the caller's).
        req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(search_es::secret_refs::MAKER_HEADER) && !k.eq_ignore_ascii_case(search_es::xpack::entsearch::sync::stream::LINK_HEADER) && !k.eq_ignore_ascii_case(search_es::xpack::entsearch::sync::roll_postgres::LINK_HEADER) && !k.eq_ignore_ascii_case(search_es::xpack::security::DORMANT_KEY_HEADER));
        self.call_as_roll(c, req, unbilled).await
    }

    /// `unbilled`: the request only manages the cluster, and runs past its spend cap
    /// ([`search_server::node::UNBILLED_HEADER`], never taken from what a person sent).
    pub(crate) async fn call_as_roll(&self, c: &SearchCluster, mut req: EsRequest, unbilled: bool) -> EsResponse {
        req.headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("authorization")
                && !k.eq_ignore_ascii_case("host")
                && !k.eq_ignore_ascii_case(search_es::remote::links::REMOTE_ACCESS_HEADER)
                && !k.eq_ignore_ascii_case(search_server::node::UNBILLED_HEADER)
        });
        if unbilled {
            req.headers.push((search_server::node::UNBILLED_HEADER.into(), "true".into()));
        }
        // Who it is made for, in the cluster's audit entries: the request's caller and address,
        // or roll itself (a job, a call nobody's request made).
        crate::audit::attach(&mut req);
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", c.name, c.password));
        req.headers.push(("Authorization".into(), format!("Basic {token}")));
        self.on_owner(&c.name, req).await
    }

    /// Runs `req` on cluster `name`'s owner node: here (waking it if it sleeps), or forwarded
    /// there signed as roll's own request.
    pub(crate) async fn on_owner(&self, name: &str, req: EsRequest) -> EsResponse {
        if self.node.get_loaded(name).is_none()
            && let Some(resp) = crate::cluster::to_owner(self, name, &req).await
        {
            return resp;
        }
        self.node.handle(req).await
    }

    /// `PUT _snapshot/{name}` on cluster `id` with `body` (Elasticsearch's), its roll secrets
    /// references (`roll://…` credential settings) written by `who`: roll secrets must let them
    /// reveal each one (else [`ControlError::Forbidden`]), and the repository keeps them as its
    /// maker, re-checked before every use ([`crate::secret_refs`]). The answer's status, content
    /// type and body, unchanged.
    pub async fn put_repository(&self, id: &str, name: &str, query: Option<&str>, body: bytes::Bytes, who: &crate::secret_refs::Who) -> Result<(u16, String, bytes::Bytes)> {
        let c = self.get(id).await?;
        let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid body: {e}")))?;
        let ty = v["type"].as_str().unwrap_or_default();
        let settings = v["settings"].as_object();
        // Whether a setting is a reference is roll secrets' parser's to say: exactly `roll://…` is
        // one, anything written like one but not exactly is refused, never kept as a value.
        let mut refs: Vec<&str> = Vec::new();
        for k in search_es::api::snapshots::credential_settings(ty) {
            let Some(v) = settings.and_then(|s| s.get(*k)).and_then(serde_json::Value::as_str) else { continue };
            match crate::secret_refs::classify(v) {
                search_es::secret_refs::Setting::Value => {}
                search_es::secret_refs::Setting::Reference => refs.push(v),
                search_es::secret_refs::Setting::Malformed(why) => {
                    return Err(ControlError::Invalid(format!("[{k}] is written like a roll secrets reference but isn't one: {why}")));
                }
            }
        }
        let mut maker = None;
        if !refs.is_empty() {
            let (holder, secrets) = self.secret_refs.holder(&c.id, "").await.map_err(ControlError::Invalid)?;
            for r in refs {
                let by = secrets.may_write(who, &holder, r).await.map_err(|e| ControlError::from(e.about(r)))?;
                maker = Some(by);
            }
        }
        let uri = match query.filter(|q| !q.is_empty()) {
            Some(q) => format!("/_snapshot/{}?{q}", urlencoding::encode(name)),
            None => format!("/_snapshot/{}", urlencoding::encode(name)),
        };
        let mut req = EsRequest::json("PUT", &uri, body);
        if let Some(m) = maker {
            req.headers.push((search_es::secret_refs::MAKER_HEADER.into(), m));
        }
        let resp = self.call_as_roll(&c, req, true).await;
        let ct = resp.header("content-type").unwrap_or("application/json").to_string();
        Ok((resp.status, ct, resp.body))
    }

    /// One Elasticsearch request on cluster `id` as its owner narrowed to the index names of
    /// `scope` (the per-index routes of the API: the request reaches no other index, also through
    /// a bulk line's `_index` or an expression), or as the owner (`None`: the routes of one
    /// cluster-wide API, synonyms sets and query rulesets, whose path the route builds): the
    /// answer's status, content type and body, unchanged. Wakes the cluster.
    pub async fn es(&self, id: &str, method: &str, uri: &str, scope: Option<&str>, content_type: Option<&str>, body: bytes::Bytes) -> Result<(u16, String, bytes::Bytes)> {
        let c = self.get(id).await?;
        let mut req = EsRequest::new(method, uri);
        if let Some(scope) = scope {
            req.headers.push((search_es::xpack::security::INDEX_SCOPE_HEADER.into(), scope.to_string()));
        }
        if let Some(ct) = content_type.filter(|_| !body.is_empty()) {
            req.headers.push(("Content-Type".into(), ct.to_string()));
        }
        req.body = body;
        let resp = self.call(&c, req).await;
        let ct = resp.header("content-type").unwrap_or("application/json").to_string();
        Ok((resp.status, ct, resp.body))
    }

    /// A credential for one link of an app's service to cluster `id` (apps' `Resources::link`):
    /// what a service needs to use the cluster's data, never the cluster's password and never
    /// its security (the [`link_role`]). An Elasticsearch-flavor cluster gets an API key with that
    /// role (`ELASTICSEARCH_URL` and `ELASTICSEARCH_API_KEY`, sent as `Authorization: ApiKey`).
    /// An OpenSearch-flavor cluster (whose clients don't send API keys) gets an internal user of
    /// its own with a role of its own ([`os_link_role`]), in `OPENSEARCH_URL` as
    /// `<user>@<cluster>:<password>@` (the node routes a Basic user named `user@cluster` to the
    /// cluster). `kept` is what [`Self::revoke_link`] takes.
    pub async fn mint_link(&self, id: &str, owner: &str) -> Result<LinkCredential> {
        let c = self.get(id).await?;
        let url = connection_of(&self.cfg, &c.name)["url"].as_str().unwrap_or_default().to_string();
        if c.flavor == "opensearch" {
            return self.mint_os_link(&c, &url).await;
        }
        let body = serde_json::to_vec(&json!({ "name": format!("link {owner}"), "role_descriptors": { "roll_link": link_role(None) } })).unwrap_or_default();
        let resp = self.call_unbilled(&c, EsRequest::json("POST", "/_security/api_key", body)).await;
        let v: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        let (200, Some(key_id), Some(key)) = (resp.status, v["id"].as_str(), v["api_key"].as_str()) else {
            return Err(ControlError::Internal(anyhow::anyhow!("making a link key of cluster {} failed ({})", c.name, resp.status)));
        };
        let api_key = base64::engine::general_purpose::STANDARD.encode(format!("{key_id}@{}:{key}", c.name));
        Ok(LinkCredential { vars: vec![("ELASTICSEARCH_URL".into(), url), ("ELASTICSEARCH_API_KEY".into(), api_key)], kept: format!("key:{key_id}") })
    }

    /// An OpenSearch-flavor cluster's link: a role and an internal user named
    /// `roll-link-<random>`, the user holding only that role.
    async fn mint_os_link(&self, c: &SearchCluster, url: &str) -> Result<LinkCredential> {
        let (name, password) = self.os_user(c, OS_LINK_PREFIX, Some(os_link_role(None)), "roll: an app's link", None, &[]).await?;
        let mut u = reqwest::Url::parse(url).map_err(|e| ControlError::Internal(anyhow::anyhow!("cluster {} has no URL: {e}", c.name)))?;
        let userinfo = (u.set_username(&format!("{name}@{}", c.name)), u.set_password(Some(&password)));
        if userinfo != (Ok(()), Ok(())) {
            return Err(ControlError::Internal(anyhow::anyhow!("cluster {}'s URL takes no credentials", c.name)));
        }
        Ok(LinkCredential { vars: vec![("OPENSEARCH_URL".into(), u.to_string().trim_end_matches('/').to_string())], kept: format!("osuser:{name}") })
    }

    /// A new internal user of an OpenSearch-flavor cluster named `<prefix><random>`, with a random
    /// password: a role of its own, `role` (one of [`KeyAccess::os_role`]'s: no security REST
    /// API, the security index restricted), else (`None`) `all_access`, which can use the security REST
    /// API like the cluster's own admin (an `admin` key is the cluster's password by another
    /// name, so it could also make a user without an expiry). `expires_ms`: it can't sign in from then on
    /// (`EXPIRES_ATTRIBUTE`, checked by the cluster). `attributes`: more of its attributes (a
    /// remote link's `REMOTE_LINK_ATTRIBUTE`). Returns its name and password.
    pub(crate) async fn os_user(&self, c: &SearchCluster, prefix: &str, role: Option<Value>, description: &str, expires_ms: Option<i64>, attributes: &[(&str, &str)]) -> Result<(String, String)> {
        let name = format!("{prefix}{}", random_string(12));
        let password = random_string(40);
        let api = "/_plugins/_security/api";
        let data = role.is_some();
        if let Some(role) = role {
            let role = self.call_unbilled(c, EsRequest::json("PUT", &format!("{api}/roles/{name}"), serde_json::to_vec(&role).unwrap_or_default())).await;
            if role.status >= 300 {
                return Err(ControlError::Internal(anyhow::anyhow!("making a role of cluster {} failed ({})", c.name, role.status)));
            }
        }
        let mut user = json!({ "password": password, "opendistro_security_roles": [if data { name.as_str() } else { "all_access" }], "description": description });
        let mut attrs = serde_json::Map::new();
        if let Some(ms) = expires_ms {
            attrs.insert(search_es::xpack::security::opensearch::EXPIRES_ATTRIBUTE.into(), json!(ms.to_string()));
        }
        for (k, v) in attributes {
            attrs.insert((*k).into(), json!(v));
        }
        if !attrs.is_empty() {
            user["attributes"] = Value::Object(attrs);
        }
        let resp = self.call_unbilled(c, EsRequest::json("PUT", &format!("{api}/internalusers/{name}"), serde_json::to_vec(&user).unwrap_or_default())).await;
        if resp.status >= 300 {
            if data {
                let _ = self.call_unbilled(c, EsRequest::new("DELETE", &format!("{api}/roles/{name}"))).await;
            }
            return Err(ControlError::Internal(anyhow::anyhow!("making a user of cluster {} failed ({})", c.name, resp.status)));
        }
        Ok((name, password))
    }

    /// Revokes what [`Self::mint_link`] made (`kept`), at once. Gone already (the key, the
    /// user, the cluster) is done. On a deleted cluster it is kept for the restore, which
    /// revokes it ([`Self::keep_revoke`]).
    pub async fn revoke_link(&self, id: &str, kept: &str) -> Result<()> {
        if !matches!(kept.split_once(':'), Some(("key" | "osuser" | "user", _))) {
            return Err(ControlError::Invalid(format!("not a link credential: {kept:?}")));
        }
        match self.get(id).await {
            Ok(c) => self.revoke_on(&c, kept).await,
            Err(ControlError::NotFound(_)) => self.keep_revoke(id, kept).await.map(drop),
            Err(e) => Err(e),
        }
    }

    /// A revoke (what [`Self::revoke_link`] takes) on deleted cluster `id`: a restore brings the
    /// cluster's security back as it was, so it is kept with the row and the restore applies it
    /// before it answers ([`Self::apply_revokes`]). `false`: `id` is no deleted cluster (purged,
    /// or never was).
    pub(crate) async fn keep_revoke(&self, id: &str, credential: &str) -> Result<bool> {
        if credential.len() > 512 {
            return Ok(false);
        }
        match self.store.record_revoke(id, credential, now(), MAX_KEPT_REVOKES).await? {
            Recorded::Yes => Ok(true),
            Recorded::Gone => Ok(false),
            Recorded::Full => Err(ControlError::Conflict(format!(
                "deleted search cluster {id} keeps {MAX_KEPT_REVOKES} revoked keys for its restore already: restore it, then revoke"
            ))),
            // Restored meanwhile: revoke it there. Hidden while a delete runs (a fleet's
            // `deleting`): retried, never "gone", or the restore would bring it back.
            Recorded::Live => match self.get(id).await {
                Ok(c) => self.revoke_on(&c, credential).await.map(|()| true),
                Err(ControlError::NotFound(_)) => Err(ControlError::Conflict(format!("search cluster {id} is being deleted; retry"))),
                Err(e) => Err(e),
            },
        }
    }

    /// Applies the revokes kept while cluster `id` was deleted, forgetting each once it is done
    /// (gone already counts). One that fails stays for the purge sweep to try again.
    pub(crate) async fn apply_revokes(&self, id: &str) {
        let pending = match self.store.revokes(id).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(cluster = id, error = %e, "reading a restored search cluster's revokes failed");
                return;
            }
        };
        if pending.is_empty() {
            return;
        }
        let c = match self.get(id).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(cluster = id, error = %e, "revoking a restored search cluster's keys failed");
                return;
            }
        };
        for credential in pending {
            let r = match self.revoke_on(&c, &credential).await {
                Ok(()) => self.store.forget_revoke(id, &credential).await.map_err(ControlError::from),
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                tracing::warn!(cluster = c.name, error = %e, "revoking a key removed while its search cluster was deleted failed; retried");
            }
        }
    }

    /// [`Self::revoke_link`] on live cluster `c`.
    async fn revoke_on(&self, c: &SearchCluster, kept: &str) -> Result<()> {
        match kept.split_once(':') {
            Some(("key", key_id)) => match self.delete_key_on(c, key_id).await {
                Ok(()) | Err(ControlError::NotFound(_)) => Ok(()),
                Err(e) => Err(e),
            },
            // A link's OpenSearch user on a cluster switched to Elasticsearch since.
            Some(("osuser", name)) if c.flavor != "opensearch" => match self.delete_key_on(c, name).await {
                Ok(()) | Err(ControlError::NotFound(_)) => Ok(()),
                Err(e) => Err(e),
            },
            Some(("osuser", name)) => {
                let api = "/_plugins/_security/api";
                for path in [format!("{api}/internalusers/{name}"), format!("{api}/roles/{name}")] {
                    let r = self.call_unbilled(c, EsRequest::new("DELETE", &path)).await;
                    if r.status >= 300 && r.status != 404 {
                        return Err(ControlError::Internal(anyhow::anyhow!("removing link user {name} of cluster {} failed ({})", c.name, r.status)));
                    }
                }
                Ok(())
            }
            Some(("user", user)) => {
                let r = self.call_unbilled(c, EsRequest::new("DELETE", &format!("/_security/user/{}", urlencoding::encode(user)))).await;
                if r.status < 300 || r.status == 404 { Ok(()) } else { Err(ControlError::Internal(anyhow::anyhow!("removing link user {user} of cluster {} failed ({})", c.name, r.status))) }
            }
            _ => Err(ControlError::Invalid(format!("not a link credential: {kept:?}"))),
        }
    }

    /// A new API key of cluster `id` (the cluster's own `_security/api_key`), for a client that
    /// mustn't share the cluster's password: `api_key` is `base64(<key id>@<cluster>:<key>)`,
    /// sent as `Authorization: ApiKey …`, and works on any host (the `@<cluster>` names the
    /// cluster). The key is in this answer only. `expires_in_s`: it stops working after that.
    /// `access` ([`KeyAccess`], default `admin`) on `indices` (default every index; `admin`
    /// takes none, it's the whole cluster's).
    pub async fn create_key(&self, id: &str, name: &str, expires_in_s: Option<i64>, access: Option<&str>, indices: Option<Vec<String>>) -> Result<Value> {
        let c = self.get(id).await?;
        if name.trim().is_empty() || name.len() > 1024 {
            return Err(ControlError::Invalid("name: 1 to 1024 characters".into()));
        }
        let access = KeyAccess::parse(access.unwrap_or("admin"))?;
        if access == KeyAccess::Admin && indices.is_some() {
            return Err(ControlError::Invalid("an admin key is the whole cluster's: indices goes with data, read or append".into()));
        }
        if access == KeyAccess::Otel && indices.is_some() {
            return Err(ControlError::Invalid(format!("an otel key reaches OpenTelemetry's own data streams ({}): it takes no indices", OTEL_STREAMS.join(", "))));
        }
        let named = indices.is_some();
        let indices = if access == KeyAccess::Otel { OTEL_STREAMS.map(String::from).to_vec() } else { key_indices(indices, access == KeyAccess::Append)? };
        if expires_in_s.is_some_and(|s| s <= 0) {
            return Err(ControlError::Invalid("expires_in_s must be positive".into()));
        }
        // OpenSearch clients sign in with a user: the key is an internal user of its own.
        if c.flavor == "opensearch" {
            let role = access.os_role(&indices, named)?;
            let expires_ms = expires_in_s.map(|s| crate::meter::now_ms().saturating_add(s.saturating_mul(1000)));
            let (user, password) = self.os_user(&c, OS_KEY_PREFIX, role, &format!("roll key: {name}"), expires_ms, &[]).await?;
            let mut out = json!({ "id": user, "name": name, "access": access.as_str(), "username": format!("{user}@{}", c.name), "password": password, "url": connection_of(&self.cfg, &c.name)["url"] });
            if access != KeyAccess::Admin {
                out["indices"] = json!(indices);
            }
            if let Some(ms) = expires_ms {
                out["expires_at"] = json!(ms / 1000);
            }
            return Ok(out);
        }
        let mut body = json!({ "name": name });
        if let Some(role) = access.es_role(&indices, named) {
            // Named by access, a data key's as it always was (the dashboard and the CLI read it).
            let named = if access == KeyAccess::Data { "roll_link".to_string() } else { format!("roll_{}", access.as_str()) };
            body["role_descriptors"] = json!({ named: role });
        }
        if let Some(s) = expires_in_s {
            body["expiration"] = json!(format!("{s}s"));
        }
        let resp = self.call_unbilled(&c, EsRequest::json("POST", "/_security/api_key", serde_json::to_vec(&body).unwrap_or_default())).await;
        let v: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        if resp.status != 200 {
            return Err(ControlError::Internal(anyhow::anyhow!("creating an API key of cluster {} failed ({}): {v}", c.name, resp.status)));
        }
        let (Some(key_id), Some(key)) = (v["id"].as_str(), v["api_key"].as_str()) else {
            return Err(ControlError::Internal(anyhow::anyhow!("the cluster answered without a key: {v}")));
        };
        let api_key = base64::engine::general_purpose::STANDARD.encode(format!("{key_id}@{}:{key}", c.name));
        // The access the key was made with: a client (roll secrets) checks it got what it asked.
        let mut out = json!({ "id": key_id, "name": name, "access": access.as_str(), "api_key": api_key, "url": connection_of(&self.cfg, &c.name)["url"] });
        if access != KeyAccess::Admin {
            out["indices"] = json!(indices);
        }
        if let Some(ms) = v["expiration"].as_i64() {
            out["expires_at"] = json!(ms / 1000);
        }
        Ok(out)
    }

    /// Revokes API key `key_id` of cluster `id` (`NotFound` when it doesn't exist or was
    /// revoked already). On a deleted cluster (by its id) it is kept for the restore, which
    /// revokes it ([`Self::keep_revoke`]): roll secrets unlinking meanwhile must not see "gone"
    /// and leave a key the restore brings back.
    pub async fn delete_key(&self, id: &str, key_id: &str) -> Result<()> {
        let c = match self.get(id).await {
            Ok(c) => c,
            Err(ControlError::NotFound(m)) => {
                let kept = match self.store.get_deleted(id).await? {
                    // Either flavor's key: the restore revokes it whatever the flavor is then.
                    Some(_) => self.keep_revoke(id, &format!("key:{key_id}")).await?,
                    None => false,
                };
                return if kept { Ok(()) } else { Err(ControlError::NotFound(m)) };
            }
            Err(e) => return Err(e),
        };
        self.delete_key_on(&c, key_id).await
    }

    /// Revokes key `key_id` of either flavor, whatever cluster `c`'s flavor is now: a key made
    /// before a switch of flavor doesn't sign in after it, but would after a switch back, so it's
    /// revoked in the cluster's security state too ([`search_es::xpack::security::DORMANT_KEY_HEADER`]).
    async fn delete_key_on(&self, c: &SearchCluster, key_id: &str) -> Result<()> {
        let api = "/_plugins/_security/api";
        let dormant = |mut req: EsRequest| {
            req.headers.push((search_es::xpack::security::DORMANT_KEY_HEADER.into(), "true".into()));
            req
        };
        // A user roll made for an OpenSearch key or link.
        let os_key = search_es::xpack::security::opensearch::KEY_USER_PREFIXES.iter().any(|p| key_id.starts_with(p));
        if c.flavor == "opensearch" && !os_key {
            // An Elasticsearch key from before the switch: invalidated, no user touched.
            let r = self.call_as_roll(c, dormant(EsRequest::new("DELETE", &format!("{api}/internalusers/{}", urlencoding::encode(key_id)))), true).await;
            return match r.status {
                s if s < 300 => Ok(()),
                404 => Err(ControlError::NotFound(format!("no API key {key_id} on cluster {}", c.name))),
                s => Err(ControlError::Internal(anyhow::anyhow!("revoking API key {key_id} of cluster {} failed ({s})", c.name))),
            };
        }
        if c.flavor == "opensearch" {
            // Only users the keys route made: never another internal user.
            if !key_id.starts_with(OS_KEY_PREFIX) {
                return Err(ControlError::NotFound(format!("no API key {key_id} on cluster {}", c.name)));
            }
            let r = self.call_unbilled(c, EsRequest::new("DELETE", &format!("{api}/internalusers/{}", urlencoding::encode(key_id)))).await;
            let _ = self.call_unbilled(c, EsRequest::new("DELETE", &format!("{api}/roles/{}", urlencoding::encode(key_id)))).await;
            return match r.status {
                s if s < 300 => Ok(()),
                404 => Err(ControlError::NotFound(format!("no API key {key_id} on cluster {}", c.name))),
                s => Err(ControlError::Internal(anyhow::anyhow!("removing key user {key_id} of cluster {} failed ({s})", c.name))),
            };
        }
        let body = serde_json::to_vec(&json!({ "ids": [key_id] })).unwrap_or_default();
        let req = EsRequest::json("DELETE", "/_security/api_key", body);
        // An OpenSearch key from before the switch: its user and role go.
        let resp = if os_key { self.call_as_roll(c, dormant(req), true).await } else { self.call_unbilled(c, req).await };
        let v: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        let revoked = v["invalidated_api_keys"].as_array().is_some_and(|a| a.iter().any(|k| k.as_str() == Some(key_id)));
        match (resp.status, revoked) {
            (200, true) => Ok(()),
            (200 | 404, false) => Err(ControlError::NotFound(format!("no API key {key_id} on cluster {}", c.name))),
            (s, _) => Err(ControlError::Internal(anyhow::anyhow!("revoking an API key of cluster {} failed ({s}): {v}", c.name))),
        }
    }

    /// The cluster's security audit entries matching `q`, newest first
    /// ([`search_server::audit`]). Never wakes the cluster: they are in object storage.
    pub async fn audit(&self, id: &str, q: &search_server::audit::AuditQuery) -> Result<Value> {
        let c = self.get(id).await?;
        let page = self.node.audit.read(&c.name, q).await?;
        let cfg = self.node.audit.config();
        Ok(json!({
            "flavor": c.flavor,
            "retention_days": cfg.retention.as_secs() / 86_400,
            "entries": page.entries,
            "more": page.more,
        }))
    }

    /// The cluster's indices (`_cat/indices`): health, status, docs, size. Wakes the cluster.
    pub async fn indices(&self, id: &str) -> Result<Vec<Value>> {
        let c = self.get(id).await?;
        let resp = self.call(&c, EsRequest::new("GET", "/_cat/indices?format=json&bytes=b&s=index")).await;
        let body: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        if resp.status != 200 {
            let reason = body.pointer("/error/reason").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| String::from_utf8_lossy(&resp.body).into_owned());
            return Err(ControlError::Internal(anyhow::anyhow!("listing indices failed ({}): {reason}", resp.status)));
        }
        let num = |v: &Value| match v {
            Value::String(s) => s.parse::<i64>().map(Value::from).unwrap_or(Value::Null),
            Value::Number(_) => v.clone(),
            _ => Value::Null,
        };
        let rows = body.as_array().cloned().unwrap_or_default();
        // The engine's live figures where the index is open (what `_stats` reports, unflushed
        // writes included); `_cat`'s otherwise.
        let loaded = self.node.get_loaded(&c.name);
        Ok(rows
            .iter()
            .map(|r| {
                let mut row = json!({
                    "index": r["index"],
                    "uuid": r["uuid"],
                    "health": r["health"],
                    "status": r["status"],
                    "primaries": num(&r["pri"]),
                    "replicas": num(&r["rep"]),
                    "docs": num(&r["docs.count"]),
                    "deleted_docs": num(&r["docs.deleted"]),
                    "size_bytes": num(&r["store.size"]),
                    "primary_size_bytes": num(&r["pri.store.size"]),
                });
                let live = loaded.as_ref().zip(r["uuid"].as_str()).and_then(|(l, uuid)| index_figures(&l.cluster, uuid));
                if let Some(f) = live {
                    // Every shard is a primary: there are no replica copies to add.
                    row["docs"] = f.docs.into();
                    row["deleted_docs"] = f.deleted_docs.into();
                    row["size_bytes"] = f.segment_bytes.into();
                    row["primary_size_bytes"] = f.segment_bytes.into();
                }
                row
            })
            .collect())
    }

    /// Runs one REST request (the dashboard console, `roll search request`). The node counts it
    /// for metering like any client's.
    /// Runs a console request (`method`, `path`, `headers` as [`ConsoleRequest`] has them) with
    /// `body` ([`ConsoleRequest::body_in`]).
    pub async fn request(&self, id: &str, method: &str, path: &str, headers: Vec<(String, String)>, body: Bytes) -> Result<ConsoleAnswer> {
        let c = self.get(id).await?;
        let shown = method;
        let method = method.trim().to_ascii_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "PATCH") {
            return Err(ControlError::Invalid(format!("unsupported method {shown}")));
        }
        let path = path.trim();
        if !path.starts_with('/') {
            return Err(ControlError::Invalid("path must start with /".into()));
        }
        let mut req = EsRequest::new(&method, path);
        req.headers = headers.into_iter().filter(|(k, _)| !k.trim().is_empty()).collect();
        if !body.is_empty() && !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            let ndjson = path.split('?').next().is_some_and(|p| p.ends_with("/_bulk") || p.ends_with("/_msearch") || p.ends_with("/_msearch/template"));
            req.headers.push(("Content-Type".into(), if ndjson { "application/x-ndjson" } else { "application/json" }.into()));
        }
        req.body = body;
        let started = std::time::Instant::now();
        let resp = self.call(&c, req).await;
        if let Some(body) = resp.stream.clone() {
            return Ok(ConsoleAnswer::Stream { status: resp.status, headers: resp.headers, body });
        }
        let took_ms = started.elapsed().as_millis() as u64;
        let is_json = resp.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("json"));
        let truncated = !resp.head && method != "HEAD" && resp.body.len() > CONSOLE_MAX_BODY;
        // HEAD answers carry the GET body for its length; clients never see it.
        let body = if resp.head || method == "HEAD" {
            String::new()
        } else {
            let mut end = resp.body.len().min(CONSOLE_MAX_BODY);
            // Cut on a character boundary.
            while end < resp.body.len() && end > 0 && (resp.body[end] & 0xC0) == 0x80 {
                end -= 1;
            }
            String::from_utf8_lossy(&resp.body[..end]).into_owned()
        };
        Ok(ConsoleAnswer::Whole(ConsoleResponse { status: resp.status, headers: resp.headers, body, json: is_json && !truncated, took_ms, truncated }))
    }

    // --- metering ---------------------------------------------------------------------------

    pub async fn usage(&self, id: &str, days: i64) -> Result<Usage> {
        let c = self.get(id).await?;
        self.usage_by(&c.id, c.created_at, c.stored_bytes, days).await
    }

    /// Cluster `id`'s usage over the last `days` (it was made at `created_at` and stores
    /// `stored_bytes` now), with its month so far: also a deleted or purged cluster's.
    pub(crate) async fn usage_by(&self, id: &str, created_at: i64, stored_bytes: i64, days: i64) -> Result<Usage> {
        let now = now();
        let since = now - days * 86_400;
        let totals = self.store.usage_since(id, since, now).await?;
        let hours = (now_ms() as f64 / 1000.0 - since.max(created_at) as f64).max(0.0) / 3600.0;
        let cost = self.cfg.pricing.cost(&totals, hours, stored_bytes);
        let month_usd = self.month_cost(id, now).await?;
        Ok(Usage { cluster_id: id.to_string(), days, hours, totals, stored_bytes, cost, month_usd })
    }

    fn start_metering(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let every = self.cfg.metering_interval;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                let Some(c) = weak.upgrade() else { return };
                if let Err(e) = c.sample().await {
                    tracing::warn!(error = %e, "search metering failed");
                }
            }
        });
    }

    fn start_gc(self: &Arc<Self>) {
        let Some(every) = self.cfg.gc_interval else { return };
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(c) = weak.upgrade() else { return };
                // One node of a fleet at a time.
                if let Some(cl) = c.cluster_leases().map(|l| l.cluster().clone())
                    && !tokio::task::spawn_blocking(move || cl.singleton("search-gc")).await.unwrap_or(false)
                {
                    continue;
                }
                // Each cluster's own window, so what its history keeps is collected as it says, and
                // at least the fleet's default (the node's, refreshed: `start_history_refresh`).
                c.refresh_history_windows().await;
                match c.store.history_windows().await {
                    Ok(all) => {
                        for (name, h) in all {
                            c.data.set_history_window(&name, h.map(|s| s.max(0) as u64 * 1000));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "reading search clusters' history windows failed; garbage collection waits");
                        continue;
                    }
                }
                let data = c.data.clone();
                drop(c);
                // `collect_garbage`'s future isn't provably `Send` (a higher-ranked lifetime in
                // search-store), so it runs on a blocking thread driven by this runtime.
                let handle = tokio::runtime::Handle::current();
                let r = tokio::task::spawn_blocking(move || handle.block_on(data.collect_garbage(every))).await;
                match r {
                    Ok(Ok(st)) => tracing::info!(stats = ?st, "search storage gc"),
                    Ok(Err(e)) => tracing::warn!(error = %e, "search storage gc failed"),
                    Err(e) => tracing::warn!(error = %e, "search storage gc panicked"),
                }
            }
        });
    }

    /// One metering pass (also called by tests): takes the node's request counts, accounts
    /// loaded time and requests, and refreshes the figures of clusters that just loaded or
    /// unloaded, and of loaded ones every `stats_interval`.
    pub async fn sample(&self) -> anyhow::Result<()> {
        // All keyed by catalog id, never by name (see `crate::meter`).
        for (id, n) in self.node.take_request_counts() {
            self.meter.count_requests(&id, n.min(i64::MAX as u64) as i64);
        }
        for (id, cpu) in self.node.take_inference_cpu() {
            self.meter.count_inference(&id, cpu);
        }
        for (id, cpu) in self.node.take_request_cpu() {
            self.meter.count_request_cpu(&id, cpu);
        }
        for (id, (input, output)) in self.node.take_tokens() {
            self.meter.count_tokens(&id, input, output);
        }
        let mut cleared = std::collections::HashMap::new();
        for (id, o) in self.node.take_observations() {
            if !o.analytics.cleared.is_empty() {
                cleared.insert(id.clone(), o.analytics.cleared.clone());
            }
            // Lost if the catalog can't take them now: they are a picture, not a bill.
            if let Err(e) = self.meter.observe(&id, o).await {
                tracing::warn!(cluster = id, error = %e, "storing search metrics failed");
            }
        }
        let at = now_ms();
        for (id, forced) in self.meter.sample(at).await? {
            let due = forced || self.refreshed.lock().get(&id).is_none_or(|t| at - t >= self.cfg.stats_interval.as_millis() as i64);
            if !due {
                continue;
            }
            if let Err(e) = self.refresh_stats(&id, at).await {
                tracing::warn!(cluster = id, error = %e, "refreshing search cluster figures failed");
                self.meter.mark_dirty(&id);
            }
        }
        // After the analytics above are in the catalog.
        Box::pin(self.run_suggestions()).await;
        // After this node's minutes are in the catalog: health alerts, then what they owe (a worker
        // of its own: a tenant's dead webhook never holds up this pass).
        // Caps after this pass's usage is in the catalog, before the alerts that read it.
        if let Err(e) = self.enforce_spend_caps().await {
            tracing::warn!(error = %e, "enforcing search spend caps failed");
        }
        if let Err(e) = self.evaluate_alerts().await {
            tracing::warn!(error = %e, "evaluating search health alerts failed");
        }
        self.spawn_delivery();
        // Exports of the clusters this node owns, after their minutes and slow log are in the
        // catalog (a worker of its own: a collector that never answers holds up nothing).
        self.spawn_exports();
        // Lists built from clicks go with their source's analytics, and after their days.
        Box::pin(self.run_judgment_lists(&cleared)).await;
        Ok(())
    }

    /// Request metrics of a cluster over `range` (`1h`, `24h` or `14d`): its buckets in the
    /// catalog plus what this node recorded since the last metering pass, in points of the
    /// range's step (only points with requests), and totals. See `docs/search/architecture.md`,
    /// "Observability".
    pub async fn metrics(&self, id: &str, range: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let Some(r) = MetricsRange::parse(range) else {
            return Err(ControlError::Invalid(format!("range must be 1h, 24h or 14d, not {range}")));
        };
        let now = now();
        let to = now - now.rem_euclid(r.step);
        let from = to - (r.points - 1) * r.step;
        let mut buckets: std::collections::BTreeMap<i64, search_server::metrics::Stats> = std::collections::BTreeMap::new();
        let mut add = |at: i64, s: &search_server::metrics::Stats| {
            if at >= from {
                buckets.entry(at - at.rem_euclid(r.step)).or_default().merge(s);
            }
        };
        for (at, s) in self.store.metrics_since(&c.id, r.res, from).await? {
            add(at, &s);
        }
        // Not flushed yet: what the cluster's owner (here) recorded since the last pass.
        for (minute, s) in self.node.peek_observations(&c.name, &c.id).minutes {
            add(minute.min(i64::MAX as u64 / 60) as i64 * 60, &s);
        }
        let mut total = search_server::metrics::Stats::default();
        let points: Vec<Value> = buckets
            .iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(at, s)| {
                total.merge(s);
                point_json(*at, s, r.step)
            })
            .collect();
        Ok(json!({
            "range": range,
            "step_s": r.step,
            "from": from,
            "to": to + r.step,
            "points": points,
            "totals": point_json(from, &total, r.points * r.step),
        }))
    }

    /// A cluster's slow log, newest first: the catalog's entries and those this node hasn't
    /// handed on yet, at most [`search_es::slowlog::MAX_ENTRIES`].
    pub async fn slowlog(&self, id: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let mut entries: Vec<Value> = self.node.peek_observations(&c.name, &c.id).slow.iter().rev().map(search_es::slowlog::Entry::to_json).collect();
        for row in self.store.slowlog(&c.id).await? {
            if entries.len() >= search_es::slowlog::MAX_ENTRIES {
                break;
            }
            if let Ok(v) = serde_json::from_str::<Value>(&row) {
                entries.push(v);
            }
        }
        Ok(json!({ "entries": entries, "max_entries": search_es::slowlog::MAX_ENTRIES }))
    }

    /// Re-reads the docs and stored bytes of the cluster with id `id` from its commit points.
    pub async fn refresh_stats(&self, id: &str, at_ms: i64) -> anyhow::Result<()> {
        let Some(c) = self.store.get(id).await? else { return Ok(()) };
        let name = c.name.as_str();
        let u = self.data.cluster_usage(name).await?;
        let loaded = self.node.get_loaded(name);
        // Loaded with every index open, the engine counts the documents exactly (unflushed
        // writes included); otherwise the commit points do. Stored bytes are always the object
        // store's: they are what is billed.
        let docs = match loaded.as_ref().map(|l| engine_figures(&l.cluster)) {
            Some(f) if f.complete_for_display() => f.docs as i64,
            _ => u.docs as i64,
        };
        let indices = match &loaded {
            Some(l) => l.cluster.state().metadata.indices.len() as i64,
            None => match self.meter.take_indices(id) {
                Some(n) => n,
                // Asleep and not seen loaded (a fresh branch): count the stored state's indices.
                None => match self.data.read_cluster(name).await? {
                    Some(st) => stored_index_count(&st.json).unwrap_or(c.indices),
                    None => 0,
                },
            },
        };
        drop(loaded);
        // What its history and backups keep is billed with what it holds.
        self.register_window(&c);
        let kept = match self.data.kept_bytes(name).await {
            Ok(k) => Some(k as i64),
            Err(e) => {
                tracing::warn!(cluster = name, error = %e, "reading what a search cluster's history and snapshots keep failed");
                None
            }
        };
        self.store.set_stats_kept(&c.id, at_ms / 1000, indices, docs, u.segment_bytes as i64, kept).await?;
        if c.own_bytes != u.own_bytes as i64 {
            self.store.set_own_bytes(&c.id, u.own_bytes as i64).await?;
        }
        let mut refreshed = self.refreshed.lock();
        if self.node.get_loaded(name).is_some() {
            refreshed.insert(id.to_string(), at_ms);
        } else {
            refreshed.remove(id);
        }
        Ok(())
    }
}

/// The number of indices in a stored cluster state (`search-es`'s `ClusterState::to_json`).
fn stored_index_count(json: &[u8]) -> Option<i64> {
    let v: Value = serde_json::from_slice(json).ok()?;
    let v = v.get("state").unwrap_or(&v);
    Some(v.get("indices")?.as_object()?.len() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_name_the_front() {
        let mut cfg = SearchConfig::local(std::env::temp_dir());
        cfg.public_host = "10.0.0.5".into();
        cfg.http_port = 9200;
        assert_eq!(connection_of(&cfg, "app")["url"], "http://10.0.0.5:9200");
        cfg.tls = true;
        cfg.http_port = 443;
        assert_eq!(connection_of(&cfg, "app")["url"], "https://10.0.0.5");
        cfg.public_url = Some("https://abc.lambda-url.eu-west-1.on.aws/".into());
        let c = connection_of(&cfg, "app");
        assert_eq!((c["url"].as_str(), c["port"].as_u64(), c["username"].as_str()), (Some("https://abc.lambda-url.eu-west-1.on.aws"), Some(443), Some("app")));
        cfg.public_url = Some("https://search.example.com:9243".into());
        cfg.domain = Some("search.example.com".into());
        assert_eq!(connection_of(&cfg, "app")["url"], "https://app.search.example.com:9243");
        cfg.public_url = Some("not a url".into());
        cfg.domain = None;
        assert_eq!(connection_of(&cfg, "app")["url"], "https://10.0.0.5");
    }

    #[test]
    fn console_bodies_keep_their_bytes() {
        let body = |b: Option<&str>| {
            let whole = Bytes::from(match b {
                Some(b) => format!(r#"{{"method":"PUT","path":"/a","body":{b}}}"#),
                None => r#"{"method":"GET","path":"/"}"#.to_string(),
            });
            let r = ConsoleRequest::parse(&whole).unwrap();
            let sent = r.body_in(&whole).unwrap();
            // A JSON value is a slice of what was read, not a copy.
            if b.is_some_and(|b| !b.starts_with('"') && b != "null") {
                assert!(whole.as_ptr_range().contains(&sent.as_ptr()));
            }
            sent
        };
        assert_eq!(body(None), Bytes::new());
        assert_eq!(body(Some("null")), Bytes::new());
        // Key order, spacing and number spelling survive (serde_json's Value would sort keys).
        assert_eq!(body(Some(r#"{"z": 1.0, "a": [1e2]}"#)), Bytes::from_static(br#"{"z": 1.0, "a": [1e2]}"#));
        assert_eq!(body(Some(r#""{\"index\":{}}\n{}\n""#)), Bytes::from_static(b"{\"index\":{}}\n{}\n"));
        assert_eq!(body(Some("42")), Bytes::from_static(b"42"));
    }

    #[test]
    fn index_counts() {
        assert_eq!(stored_index_count(br#"{"format":1,"indices":{"a":{},"b":{}}}"#), Some(2));
        assert_eq!(stored_index_count(br#"{"state":{"indices":{}}}"#), Some(0));
        assert_eq!(stored_index_count(b"nope"), None);
    }

    #[test]
    fn names() {
        for ok in ["a", "app", "app-dev", "yaml-1234-w1-3", "a1", &"a".repeat(63)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "1app", "-app", "app-", "App", "my_app", "a.b", "a@b", "a:b", &"a".repeat(64), "é"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn specs() {
        let c = SearchCluster {
            id: "srch_x".into(),
            name: "app".into(),
            region: "local".into(),
            flavor: "opensearch".into(),
            password: "pw".into(),
            idle_timeout_s: 0,
            max_in_flight: 3,
            max_body_mb: 2,
            destructive_requires_name: false,
            parent_id: None,
            parent_at: None,
            created_at: 0,
            password_rotated_at: None,
            indices: 0,
            docs: 0,
            stored_bytes: 0,
            own_bytes: 0,
            loaded_on: None,
            wake_at: None,
            owner: None,
            made_by: None,
            restored_at: None,
            ip_allowlist: vec![IpRule { cidr: "203.0.113.0/24".into(), description: None }],
            cors: None,
            browser_per_minute: None,
            inherit_pending: false,
            reindex_whitelist: vec!["es.example.com:443".into()],
            protected: false,
            project_id: None,
            parent_now: false,
            spend_cap_usd: None,
            spend_capped_at: None,
            history_s: None,
            expires_at: None,
            kept_bytes: 0,
            history_from: None,
            delete_stopped: None,
        };
        let s = spec_for(&c);
        assert!(s.ip_allowlist.contains("::ffff:203.0.113.9".parse().unwrap()) && !s.ip_allowlist.is_open());
        assert_eq!(s.reindex_whitelist, Some(vec!["es.example.com:443".to_string()]));
        assert_eq!(s.name, "app");
        assert_eq!(s.dialect, Dialect::OpenSearch);
        assert_eq!(s.credentials.len(), 1);
        assert_eq!(s.credentials[0].secret, "pw");
        // "Always on" must not overflow the node's millisecond arithmetic.
        assert!(s.idle_unload.unwrap().as_millis() < u64::MAX as u128);
        assert_eq!((s.max_in_flight, s.max_body_bytes, s.destructive_requires_name), (3, Some(2 << 20), false));
        let s = spec_for(&SearchCluster { idle_timeout_s: 60, flavor: "elasticsearch".into(), ..c });
        assert_eq!(s.idle_unload, Some(Duration::from_secs(60)));
        assert_eq!(s.dialect, Dialect::Elasticsearch);
    }

    #[test]
    fn ids_and_secrets() {
        let id = new_id();
        assert!(id.starts_with("srch_") && id.len() == 17);
        assert_ne!(new_id(), id);
        let pw = random_string(32);
        assert_eq!(pw.len(), 32);
        // No '_' in secrets: Bearer tokens are `<cluster>_<secret>`, split at the last '_'.
        assert!(!pw.contains('_'));
    }
}
