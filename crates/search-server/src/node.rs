//! A multi-tenant node: many clusters in one process, loaded on the first request and unloaded
//! when idle.
//!
//! - **Routing and auth** ([`crate::auth`]): every request names its cluster through its
//!   credentials or host name; the [`Catalog`] says whether it exists and which secrets it
//!   accepts. In dev mode ([`NodeConfig::default_cluster`]) everything goes to one cluster
//!   without authentication.
//! - **Wake on request.** A cluster that isn't loaded is opened by the first request;
//!   concurrent first requests share one open. With leases ([`Node::set_leases`]) the node
//!   first takes the cluster's lease and writes under its epoch; a cluster another node owns
//!   is refused with 503 and `X-Roll-Search-Owner`, which the front proxy follows. Then the
//!   metadata is read, and — when the [`StoreProvider`] keeps clusters in search-store — every
//!   shard's commit point, its segments (from the cache) and the WAL past it ([`persist`]).
//! - **Durability.** After each request the node makes its writes durable as the index's
//!   `index.translog.durability` asks before the response leaves; a failure turns the
//!   response into the error and, if memory may now be ahead of storage, unloads the cluster.
//! - **Limits.** Each cluster has a request rate, a budget of body bytes in flight, a body size
//!   limit and a cap on requests in flight with a queue of the same size behind it; beyond them
//!   requests get 429. Requests then take a node-wide running slot, granted round-robin across
//!   clusters ([`FairScheduler`]), so a noisy tenant can't starve quiet ones. Admission has two
//!   steps: [`Node::enter`] authenticates and pins the cluster (it can't be unloaded while a
//!   lease exists), then [`Lease::acquire`] takes the permits. The HTTP layer reads the body in
//!   between, so a slow client never holds a permit.
//! - **Residency protocol.** A request counts itself in `in_flight` and only then checks
//!   `closed`; unload sets `closed` and only then checks `in_flight`, both under the map lock
//!   for unload. With sequentially consistent atomics one side always sees the other: either
//!   unload backs off, or the request retries against a fresh load. No request ever runs on a
//!   cluster instance that has been unloaded (two live instances would overwrite each other).
//! - **Idle unload.** A cluster with no request for its idle timeout (its own
//!   [`ClusterSpec::idle_unload`], else the node's) is unloaded: its shards are
//!   committed to object storage and detached from the WAL, its lease released, its memory
//!   dropped and returned to the OS. A cluster holding what lives only in memory (an open
//!   scroll or point in time, until the last is closed or expires; a running task) isn't idle. Woken
//!   clusters keep their node id ([`stable_node_id`]) and `cluster_uuid`, so ids clients hold
//!   stay valid. Every background task (idle reaper, lease renewal, async
//!   WAL sync, flushes) exists only while a cluster that needs it is loaded, so a node with no
//!   loaded cluster runs no timer at all ([`Node::background_tasks`]). A cluster whose documents
//!   live only in memory (the [`StoreProvider`] has no [`StoreProvider::data`]) is never unloaded
//!   automatically while it holds any, unless [`NodeConfig::unload_memory_only`] says losing
//!   them is fine: a provider wrapper that forgot to forward `data()` keeps its tenants' data
//!   resident instead of silently dropping it.
//! - **Admission fast path.** A request for a loaded cluster takes one read lock of the cluster
//!   map, checks its credentials against the instance's shared description (no copy) and
//!   counts itself in flight; only a wake goes through the catalog and the transition lock.
//! - **Memory budgets** ([`Node::enforce_memory`], run by the reaper every 2 s and before every
//!   wake): a cluster past its own `max_resident_bytes` is committed (buffers become segment
//!   files); past the node's `memory_budget`, the least recently used clusters with nothing in
//!   flight are unloaded.
//! - **Metering** ([`Node::take_request_counts`], [`Node::take_request_cpu`], [`Node::take_tokens`]):
//!   requests admitted per cluster since the last call, the CPU time they took on every thread
//!   they ran on (`search_index::cpu`), and completions' provider tokens, counted per instance and
//!   carried over when an instance unloads. Counts and
//!   observations are keyed by the cluster's catalog id ([`Loaded::id`]), never its name: a
//!   name freed by a delete may be taken again before the next pass, and what the old cluster
//!   left goes with it ([`Node::forget_cluster`]), never to the new one.
//! - **Observability** ([`Node::take_observations`]): each loaded cluster's request metrics
//!   ([`crate::metrics`]: requests, responses by class, 429 rejections and latency per kind of
//!   request, by the minute) and its slow log entries (`search_es::slowlog`), handed to whoever
//!   meters, and carried over the same way when an instance unloads. Latency is the time from
//!   taking the cluster's permits (queueing included) to the answer being durable. Search
//!   analytics (`search_es::analytics`: the buckets of the indices that turned them on, and the
//!   indices whose analytics went) travel with them.
//! - **Live spec changes** ([`Node::update_spec`]): limits and credentials apply to the loaded
//!   instance at once, and to one still waking (the wake re-reads the catalog before it
//!   publishes, and updates made after that wait in `pending_specs` for the publishing opener).
//! - **Shutdown** ([`Node::shutdown`]): refuses new loads, unloads every cluster (flushing and
//!   handing the leases back, so another node can take over at once) and closes the WAL.

use crate::allow::Origin;
use crate::auth::{self, Presented};
use crate::catalog::{Catalog, ClusterSpec, StoreProvider};
use crate::lease::Leases;
use crate::limits::{ByteBudget, FairPermit, FairScheduler, Full, RateLimiter, Reservation};
use crate::persist::{self, ClusterData, TaskCount, TaskGuard};
use async_trait::async_trait;
use parking_lot::Mutex;
use search_es::{Cluster, ClusterConfig, Dialect, EsError, EsRequest, EsResponse};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{OnceCell, Semaphore};

/// `http.max_content_length` default.
pub const DEFAULT_MAX_BODY: usize = 100 * 1024 * 1024;
/// Default lease time to live.
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(10);
/// Memory set aside for a cluster being woken, when the node has a memory budget.
const WAKE_ROOM: u64 = 1 << 20;
/// How often memory budgets are checked while clusters are loaded.
const MEMORY_CHECK: Duration = Duration::from_secs(2);
/// How often loaded clusters are looked through for quiet shards.
const QUIET_LOOK: Duration = Duration::from_secs(600);
/// Response header naming the node that owns a cluster this node refused.
pub const OWNER_HEADER: &str = "X-Roll-Search-Owner";
/// Why a task stopped when its cluster moved to another node ([`Node::hand_over`]): its
/// `canceled` reason, where Elasticsearch's `_tasks/_cancel` says "by user request".
pub const HANDED_OVER: &str = "the node handed the cluster over";
/// Node setting: the clusters, comma-separated, that read service account tokens from
/// `<path.conf>/service_tokens`. The file is the node's: on a node serving many clusters a
/// token in it would sign in as `elastic/fleet-server` on every one of them, so only the
/// clusters named here read it. A dev-mode node ([`NodeConfig::default_cluster`]) serves one
/// cluster, which reads it as Elasticsearch does. Under `roll.security.`, so no tenant sees it.
pub const FILE_SERVICE_TOKEN_CLUSTERS: &str = "roll.security.service_token_file.clusters";

#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// The name the node reports (`GET /` `name`).
    pub node_name: String,
    /// The node's identity for ownership leases (default: `node_name`); unique per node.
    pub node_id: Option<String>,
    /// DNS suffix of cluster host names, for SNI/`Host` routing (`search.example.com`).
    pub domain: Option<String>,
    /// Unload clusters idle this long (`None`: never).
    pub idle_unload: Option<Duration>,
    /// How long past its last request a cluster's open scrolls and points in time keep it
    /// loaded (until the last one expires, at most this): a slow exporter keeps its scroll, a
    /// forgotten one doesn't pin its cluster for its whole keep-alive.
    pub context_pin: Duration,
    /// `http.max_content_length`.
    pub max_body_bytes: usize,
    /// Dev mode: serve this cluster to every request, without authentication.
    pub default_cluster: Option<String>,
    /// Node settings every cluster reports (Elasticsearch's `-E`): `node.attr.*`,
    /// `node.processors`.
    pub node_settings: Vec<(String, String)>,
    /// Publish Elasticsearch's test features (for the YAML REST suites).
    pub test_features: bool,
    /// Let node stats report the host's real numbers. Only for nodes serving a single tenant
    /// (the dev server): on shared nodes they would leak other tenants' load and the host's
    /// disks, so clusters report synthetic figures.
    pub host_metrics: bool,
    /// Requests running at once on the node, granted fairly across clusters (0: twice the
    /// cores; `usize::MAX`: no node-wide cap). Writes hold at most a quarter of them (`cores / 2`
    /// of `2 × cores`, rounded down), but two where half the slots allow it (a 2-vCPU node keeps
    /// 2 of its 4, as before; with one slot, nothing is set apart): a write
    /// keeps more than one hardware thread busy (its own, its preparation on the shared pool, the
    /// refreshes and merges it causes), so that many fill the node's CPU. Searches and every other
    /// request may use any free slot: searches never wait behind writes, and writes can't take
    /// the whole node (Elasticsearch's separate `write` and `search` pools). One cluster may hold
    /// all but one of the write slots when no other cluster writes
    /// ([`ClusterConfig::write_processors`]).
    pub max_running: usize,
    /// Lease time to live, with [`Node::set_leases`].
    pub lease_ttl: Duration,
    /// Request body bytes all clusters together may have in flight; each cluster's own budget
    /// (`ClusterSpec::max_in_flight_bytes`) is charged to it too, and a body past it gets 429.
    /// `None`: no node budget.
    pub max_in_flight_bytes: Option<usize>,
    /// Memory all loaded clusters together may hold (indexing buffers, in-heap segments,
    /// version maps; [`Usage::resident_bytes`]) and what their requests hold
    /// ([`Node::request_memory`]), together. Past it, the least recently used clusters with no
    /// request in flight are unloaded (requests can't be), and waking another cluster first makes
    /// room; a request that would take residents and requests past it fails with
    /// `circuit_breaking_exception`. `None`: no node budget for loaded clusters, and half of the
    /// host's memory for residents and requests.
    pub memory_budget: Option<u64>,
    /// What every cluster's caches (shard request caches, compiled scripts) may hold together,
    /// in bytes, taken out of the node's budget for requests (`None`: 2% of it). Outside request
    /// admission, so caches never crowd out requests: an entry that doesn't fit isn't cached.
    pub cache_memory: Option<u64>,
    /// Memory documents being inverted may add to the indexing buffers of every cluster at once
    /// (`search_index::buffer::AnalysisBudget`); past it a document is refused with a 429
    /// `circuit_breaking_exception`. `None`: a quarter of `memory_budget`, or 1 GiB without one.
    pub max_analysis_bytes: Option<usize>,
    /// Pool merge threads the node lends its persistent shards beside each merging shard's own
    /// (`search_index::merge::budget`). `None`: half the processors; 0: every shard merges on one
    /// thread, with no fan-out.
    pub merge_threads: Option<usize>,
    /// Let idle and memory-budget unloads drop clusters whose documents live only in memory
    /// (a [`StoreProvider`] without [`StoreProvider::data`]): they lose every document and keep
    /// only their metadata. For tests and throwaway nodes. Off: such a cluster stays loaded
    /// while it holds documents ([`Node::unload`] still unloads it when asked to).
    pub unload_memory_only: bool,
    /// How old a durable snapshot copy no recorded snapshot uses (a crash between capturing
    /// and recording a snapshot) must be before the sweep after a wake drops it
    /// ([`search_es::api::snapshots::sweep_leftover_copies`]).
    pub snapshot_leftover_grace: Duration,
    /// Seals the secrets clusters store (`search_es::seal`; `None`: refused, see
    /// `unsealed_secrets`).
    pub sealer: Option<Arc<search_es::seal::Sealer>>,
    /// Without a sealer, store the secrets clients give in the clear instead of refusing them
    /// (`search_es::ClusterConfig::unsealed_secrets`): local development and tests only.
    pub unsealed_secrets: bool,
    /// The name roll's default snapshot repository is registered under in every cluster whose
    /// data is in object storage (`search_es::api::snapshots::install_default_repository`;
    /// `None`: none).
    pub default_repository: Option<String>,
    /// Reaches other roll search clusters as remote clusters (`search_es::remote::links`; the
    /// control plane's); `None`: remotes reach only the node itself.
    pub links: Option<Arc<dyn search_es::remote::links::Links>>,
    /// Where clusters' cross-cluster replication grants are kept, as leaders
    /// (`search_es::xpack::ccr::FollowGrants`: roll search's control plane); `None`: no cluster
    /// of the node can be followed.
    pub follow_grants: Option<Arc<dyn search_es::xpack::ccr::FollowGrants>>,
    /// How follower indices are driven ([`persist::FollowConfig`]).
    pub follow: persist::FollowConfig,
    /// Owners' verified sites and crawls of unverified ones, for the web crawler
    /// (`search_es` `crawler::verify::Sites`; the control plane's catalogue); `None`: every site
    /// is unverified and crawls are counted on the node.
    pub sites: Option<Arc<dyn search_es::xpack::entsearch::sync::crawler::verify::Sites>>,
    /// How long and how much each cluster's audit log keeps ([`crate::audit`]).
    pub audit: crate::audit::AuditConfig,
    /// The embedding pool every cluster's E5 inference endpoints run on ([`crate::embed`]);
    /// `None`: they answer as on a cluster without ML nodes. Its memory counts against
    /// `memory_budget`.
    pub embedder: Option<Arc<crate::embed::EmbedPool>>,
    /// Resolves the credential references clusters' snapshot repositories name
    /// (`search_es::secret_refs`); `None`: they're refused.
    pub secret_refs: Option<search_es::secret_refs::Resolver>,
    /// roll streams, for clusters' `roll_stream` connectors; `None`: they fail.
    pub streams: Option<search_es::xpack::entsearch::sync::stream::Streams>,
    /// roll Postgres, for clusters' `roll_postgres` connectors; `None`: they fail.
    pub roll_postgres: Option<search_es::xpack::entsearch::sync::roll_postgres::Postgres>,
    /// Where branches' states were copied from (`search_es::ClusterConfig::lineage`); `None`:
    /// nowhere readable.
    pub lineages: Option<Arc<dyn Lineages>>,
}

/// The states a branch's state may have been copied from, by its parent's catalog id
/// ([`search_es::seal::Lineage`]): read only when a branch's secrets need telling apart.
pub trait Lineages: Send + Sync + std::fmt::Debug {
    fn of(&self, parent: &str) -> Arc<dyn search_es::seal::Lineage>;
}

impl NodeConfig {
    /// [`NodeConfig::max_analysis_bytes`] as it applies.
    pub fn analysis_limit(&self) -> usize {
        self.max_analysis_bytes.unwrap_or_else(|| self.memory_budget.map_or(1 << 30, |m| usize::try_from(m / 4).unwrap_or(usize::MAX)))
    }
}

impl Default for NodeConfig {
    fn default() -> Self {
        NodeConfig {
            node_name: "roll-search".into(),
            node_id: None,
            domain: None,
            idle_unload: Some(Duration::from_secs(300)),
            context_pin: Duration::from_secs(600),
            max_body_bytes: DEFAULT_MAX_BODY,
            default_cluster: None,
            node_settings: Vec::new(),
            test_features: false,
            host_metrics: false,
            max_running: 0,
            lease_ttl: DEFAULT_LEASE_TTL,
            max_in_flight_bytes: None,
            memory_budget: None,
            cache_memory: None,
            max_analysis_bytes: None,
            merge_threads: None,
            unload_memory_only: false,
            snapshot_leftover_grace: search_es::api::snapshots::LEFTOVER_GRACE,
            sealer: None,
            unsealed_secrets: false,
            default_repository: None,
            links: None,
            follow_grants: None,
            follow: persist::FollowConfig::default(),
            sites: None,
            audit: crate::audit::AuditConfig::default(),
            embedder: None,
            secret_refs: None,
            streams: None,
            roll_postgres: None,
            lineages: None,
        }
    }
}

/// Engine hooks around a cluster's residency (warm-up on wake, metering).
#[async_trait]
pub trait LifecycleHooks: Send + Sync + 'static {
    async fn loaded(&self, _cluster: &Arc<Cluster>) {}
    async fn unloading(&self, _cluster: &Arc<Cluster>) {}
}

struct NoHooks;
impl LifecycleHooks for NoHooks {}

/// The lease a loaded cluster is held under.
#[derive(Clone, Copy, Debug)]
struct HeldLease {
    epoch: u64,
}

/// A loaded cluster.
pub struct Loaded {
    pub cluster: Arc<Cluster>,
    /// Durable shards (`None`: the cluster lives in memory).
    pub data: Option<Arc<ClusterData>>,
    /// The cluster's metadata store (closed when it unloads).
    meta: Arc<crate::meta_guard::CheckedMeta>,
    /// The catalog's description, refreshed with [`Node::update_spec`] (credential rotation).
    spec: parking_lot::RwLock<Arc<ClusterSpec>>,
    /// Milliseconds since the node started, at the last request.
    last_used: AtomicU64,
    in_flight: AtomicUsize,
    /// Streamed answers being sent ([`Lease::hold`]), counted here instead of in `in_flight`.
    streaming: AtomicUsize,
    /// It's unloaded, maybe with answers still being sent: what they count from now on is theirs to hand on
    /// ([`Node::carry_over`]).
    unloaded: AtomicBool,
    /// It moves to another node, and what still runs on it was told to end ([`Node::end_requests`]).
    leaving: AtomicBool,
    waiting: AtomicUsize,
    permits: Arc<Semaphore>,
    /// Permits to retire as they come back (`max_in_flight` lowered while they were in use).
    permit_debt: AtomicUsize,
    closed: AtomicBool,
    rate: Mutex<Option<Arc<RateLimiter>>>,
    /// Browser keys' rate limits ([`crate::browser`]), counted here on the cluster's owner.
    browser: crate::browser::Limiter,
    /// Browser keys' requests and refusals not handed on yet ([`Node::take_observations`]).
    browser_usage: crate::browser::Usage,
    bytes: Arc<ByteBudget>,
    requests: AtomicU64,
    /// `requests` as last reported by [`Node::take_request_counts`].
    metered: AtomicU64,
    /// CPU nanoseconds its requests took on this node, on every thread they ran on
    /// (`search_index::cpu`: polls, blocking searches, search pool slices).
    cpu: search_index::cpu::Sink,
    /// `cpu` as last reported by [`Node::take_request_cpu`].
    cpu_metered: AtomicU64,
    /// Request metrics not handed on yet ([`Node::take_observations`]).
    pub metrics: crate::metrics::Recorder,
    lease: Option<HeldLease>,
    name: Arc<str>,
    /// The node's body limit, for specs without their own.
    default_max_body: usize,
    /// An automatic unload was refused because its documents live only in memory (logged once).
    kept_volatile: AtomicBool,
    /// How long waking took.
    pub wake_time: Duration,
    pub recovery: persist::RecoveryStats,
}

impl Loaded {
    pub fn spec(&self) -> Arc<ClusterSpec> {
        self.spec.read().clone()
    }

    /// Requests that run on it and answers it still sends. (In this order: one that begins to stream meanwhile counts at least once.)
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst) + self.streaming.load(Ordering::SeqCst)
    }

    /// What metering and observations key the cluster by: its catalog id
    /// (`ClusterSpec::catalog_id`), or its name on a node without a catalog.
    pub fn id(&self) -> &str {
        self.cluster.config.catalog_id.as_deref().unwrap_or(&self.name)
    }

    /// Counts a browser key's request (`request`: a new one) or its refusal ([`crate::browser::Usage`]).
    fn count_browser(&self, id: &str, request: bool, why: Option<crate::browser::Reason>, user: Option<&str>, origin: Option<&str>) {
        self.browser_usage.count(crate::metrics::minute_of(std::time::SystemTime::now()), id, request, why, user, origin);
    }

    /// Requests served since the cluster loaded.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    /// Requests not reported yet (each is reported once, by whoever swaps `metered` past it).
    fn unmetered(&self) -> u64 {
        let now = self.requests.load(Ordering::SeqCst);
        // `fetch_max`: of two reporters that raced, the one that read less reports nothing, and
        // the mark never moves back (a `swap` could store the smaller value and report again).
        now.saturating_sub(self.metered.fetch_max(now, Ordering::SeqCst))
    }

    /// CPU nanoseconds of its requests not reported yet (as [`Loaded::unmetered`]).
    fn unmetered_cpu(&self) -> u64 {
        let now = self.cpu.load(Ordering::SeqCst);
        now.saturating_sub(self.cpu_metered.fetch_max(now, Ordering::SeqCst))
    }

    /// The lease epoch the cluster is written under (0: no leases).
    pub fn epoch(&self) -> u64 {
        self.lease.map_or(0, |l| l.epoch)
    }

    /// Request body bytes in flight.
    pub fn bytes_in_flight(&self) -> usize {
        self.bytes.used()
    }

    /// Whether work that lives only in memory still needs the cluster loaded: a running task.
    /// Running OpenSearch jobs (ISM steps) and connector syncs write through the cluster like
    /// requests do.
    fn pinned(&self) -> bool {
        self.in_use_by_work() || self.cluster.xpack.connector_syncs.busy()
    }

    /// [`Loaded::pinned`] but for `roll_stream` connectors' syncs, which keep the cluster loaded
    /// while they write but aren't a use of it: they never move its idle clock.
    fn in_use_by_work(&self) -> bool {
        let syncs = &self.cluster.xpack.connector_syncs;
        !self.cluster.tasks.is_empty() || self.cluster.jobs.busy() || (syncs.busy() && !syncs.only_streams())
            || self.cluster.xpack.alerting_runs.busy()
            || self.cluster.xpack.watcher_runs.busy()
            // A following cluster stays loaded (a sleeping follower would lag without bound),
            // and so does one whose follower hasn't finished stopping.
            || self.data.as_ref().is_some_and(|d| d.follow_busy(&self.cluster))
    }

    /// Whether open scrolls or points in time keep the cluster loaded at `now_ms`: until the
    /// last one expires, but at most `cap` past the cluster's last request. Their keep-alive is
    /// the client's to choose, so one forgotten doesn't pin the cluster for all of it: past the
    /// cap the cluster goes when idle, its contexts with it, and a later page answers
    /// `search_context_missing_exception`, as after an Elasticsearch node restart. Expired
    /// contexts are dropped here (every reaper tick), so their searchers and their charge on
    /// the `request` breaker go even on a cluster that never opens or reads another one.
    fn held_by_contexts(&self, now_ms: u64, cap: Duration) -> bool {
        self.cluster.contexts.latest_expiry().is_some() && now_ms.saturating_sub(self.last_used.load(Ordering::SeqCst)) < cap.as_millis() as u64
    }
}

type Slot = Arc<OnceCell<Arc<Loaded>>>;

/// What a cluster costs (metering, the dashboard).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub loaded: bool,
    /// Live documents (Lucene-level, nested included) and deleted ones.
    pub docs: u64,
    pub deleted_docs: u64,
    /// Segment bytes (stored).
    pub store_bytes: u64,
    /// Memory held while loaded (indexing buffers, in-heap segments, version maps).
    pub resident_bytes: u64,
    pub requests: u64,
}

/// A cluster's request metrics, slow log entries and search analytics not handed on yet
/// ([`Node::take_observations`]).
#[derive(Debug, Default)]
pub struct Observed {
    /// Unix minutes and what they saw, oldest first.
    pub minutes: Vec<(u64, crate::metrics::Stats)>,
    /// Oldest first.
    pub slow: Vec<search_es::slowlog::Entry>,
    /// Search analytics: buckets, and the indices whose analytics went (their kept rows go).
    pub analytics: search_es::analytics::Taken,
    /// Browser keys' usage ([`crate::browser::Usage`]): key id, unix minute, what it saw.
    pub browser: Vec<(String, u64, crate::browser::KeyStats)>,
}

/// Browser key minutes an unloaded cluster keeps for the next pass (the oldest go first).
const MAX_UNOBSERVED_BROWSER: usize = crate::browser::MAX_KEYS_COUNTED * 16;

impl Observed {
    pub fn is_empty(&self) -> bool {
        self.minutes.is_empty() && self.slow.is_empty() && self.analytics.is_empty() && self.browser.is_empty()
    }

    /// Adds `o` (newer) to this.
    fn extend(&mut self, o: Observed) {
        self.minutes.extend(o.minutes);
        self.slow.extend(o.slow);
        self.analytics.extend(o.analytics);
        self.browser.extend(o.browser);
        let over = self.slow.len().saturating_sub(search_es::slowlog::MAX_ENTRIES);
        self.slow.drain(..over);
        let over = self.browser.len().saturating_sub(MAX_UNOBSERVED_BROWSER);
        self.browser.drain(..over);
    }

    fn take_from(l: &Loaded) -> Observed {
        Observed {
            minutes: l.metrics.take().into_iter().map(|(m, s)| (m, *s)).collect(),
            slow: l.cluster.engine.slowlog.take(),
            analytics: l.cluster.analytics.take(),
            browser: l.browser_usage.take(),
        }
    }
}

pub struct Node {
    pub catalog: Arc<dyn Catalog>,
    pub stores: Arc<dyn StoreProvider>,
    pub cfg: NodeConfig,
    hooks: Arc<dyn LifecycleHooks>,
    /// Read on every request, written only by wakes and unloads.
    clusters: parking_lot::RwLock<HashMap<String, Slot>>,
    /// What reindex from remote may use on this node, shared by every cluster it serves (its
    /// operator's settings; no tenant's raise it).
    reindex: Arc<search_es::api::remote::RemoteNode>,
    /// The node's connector sync slots, shared fairly by every cluster it serves
    /// ([`search_es::slots`]).
    connector_slots: Arc<search_es::slots::Slots>,
    reaper: AtomicBool,
    /// A loaded cluster has an idle timeout or memory budget of its own: the reaper must run
    /// even when the node has neither. Cleared when the reaper stops (nothing loaded).
    reaper_wanted: AtomicBool,
    /// Notified on every unload: lets the reaper and renewer exit as soon as nothing is loaded.
    residency: Arc<tokio::sync::Notify>,
    renewer: AtomicBool,
    epoch: Instant,
    /// Serializes loads and unloads of the same cluster. Entries live only while someone
    /// holds or waits for them ([`Transition`] removes the last one).
    transitions: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    fair: Option<Arc<FairScheduler>>,
    /// Writes' share of `fair` (`_bulk`, index, update, delete: Elasticsearch's `write` pool):
    /// a quarter of its slots, at least two where half allow it. A write takes one of these
    /// before its running slot, so writes never hold more than half the node's slots and a
    /// search always finds the rest ([`NodeConfig::max_running`]). Granted round-robin by cluster, so one cluster alone may
    /// hold all but one of them and several writing share them evenly.
    fair_write: Option<Arc<FairScheduler>>,
    /// Checks of passwords that have to be hashed.
    passwords: Arc<crate::passwords::Passwords>,
    leases: OnceLock<Arc<dyn Leases>>,
    /// Spec updates that arrived while their cluster was loading ([`Node::update_spec`]).
    pending_specs: Mutex<HashMap<String, ClusterSpec>>,
    /// Requests of unloaded instances not reported yet ([`Node::take_request_counts`]), by
    /// [`Loaded::id`].
    unmetered: Mutex<HashMap<String, u64>>,
    /// Provider tokens of unloaded instances not reported yet ([`Node::take_tokens`]), by
    /// [`Loaded::id`].
    unmetered_tokens: Mutex<HashMap<String, (u64, u64)>>,
    /// Request CPU nanoseconds of unloaded instances not reported yet ([`Node::take_request_cpu`]),
    /// by [`Loaded::id`].
    unmetered_cpu: Mutex<HashMap<String, u64>>,
    /// What verifies the own API keys of clusters unloaded here at their spend cap
    /// (`search_es::xpack::security::api_keys::KeyRecords`), by name with the catalog id they
    /// belong to: a key of the cluster's gets the cap's 429 while it sleeps, anyone else a missing
    /// cluster's 401. Kept only for a capped cluster that sleeps here: from its unload until it
    /// loads again (its keys change only while it's loaded), and never past its delete or a hand
    /// over (the next owner keeps its own). Consulted only for the same catalog id, so a name
    /// taken again after a delete never meets the old cluster's keys.
    capped_keys: Mutex<HashMap<String, (Option<String>, search_es::xpack::security::api_keys::KeyRecords)>>,
    /// Observations of unloaded instances not handed on yet ([`Node::take_observations`]), by
    /// [`Loaded::id`].
    unobserved: Mutex<HashMap<String, Observed>>,
    /// Makes a running reaper re-plan its tick (a cluster with a memory budget loaded).
    reaper_kick: Arc<tokio::sync::Notify>,
    tasks: Arc<TaskCount>,
    shutting_down: AtomicBool,
    /// Wakes and unloads since start.
    pub wakes: AtomicU64,
    pub unloads: AtomicU64,
    /// Every cluster's security audit log.
    pub audit: Arc<crate::audit::AuditLogs>,
    /// What requests on every cluster hold together (aggregations, ES|QL, kept results),
    /// whatever the tenants set their `request` breakers to: one budget with the loaded clusters'
    /// resident memory, the operator's `memory_budget` (or else half of the host's memory, or of
    /// its cgroup's `memory.max` when lower: [`search_es::breaker::Breakers::node_budget`]). The reaper tells it what clusters hold
    /// resident ([`Node::enforce_memory`]); requests get the rest.
    pub request_memory: Arc<search_es::breaker::MemoryBudget>,
    /// What every cluster's caches hold together ([`NodeConfig::cache_memory`]): the parent of
    /// each cluster's cache budget, its limit taken out of [`Node::request_memory`]'s, so
    /// requests, residents and caches together stay within the node's budget.
    pub cache_memory: Arc<search_es::breaker::MemoryBudget>,
    /// Request body bytes in flight across clusters (`NodeConfig::max_in_flight_bytes`).
    body_bytes: Arc<ByteBudget>,
    /// Memory documents being inverted may add to every cluster's buffers at once
    /// (`NodeConfig::max_analysis_bytes`).
    analysis: Arc<search_index::buffer::AnalysisBudget>,
    /// The extra merge threads every cluster's shards share, fairly by owner, then cluster, then
    /// shard ([`search_index::merge::budget`]).
    merges: Arc<search_index::merge::budget::MergeBudget>,
}

/// Holds a cluster's transition lock; drops the map entry when nobody else wants it.
struct Transition<'a> {
    node: &'a Node,
    name: &'a str,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for Transition<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut map = self.node.transitions.lock();
        // Only the map's own reference left: no holder, no waiter (waiters clone it under this lock).
        if map.get(self.name).is_some_and(|m| Arc::strong_count(m) == 1) {
            map.remove(self.name);
        }
    }
}

/// A request admitted to a cluster: holds its place in the in-flight count (which keeps the
/// cluster loaded) until dropped, and the permits once [`Lease::acquire`]d.
pub struct Lease {
    pub loaded: Arc<Loaded>,
    node: Arc<Node>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    /// The node-wide running slot, and a write's slot of the writes' share; given back as soon
    /// as the cluster has answered (waiting for durability needs no CPU), and while the request
    /// waits on a remote service ([`Slots`]).
    slots: Option<Arc<Slots>>,
    /// The request's thread pool slot (or refusal), taken before the running slot so a request
    /// queued for its pool doesn't hold one; handed to search-es with the request.
    admitted: Mutex<Option<search_es::rest::Admitted>>,
    bytes: Reservation,
    dialect: Dialect,
    /// Who the node authenticated with the cluster's own credentials (the owner, `elastic`, or
    /// a credential's user); search-es trusts it ([`search_es::rest::Verified::ClusterUser`]).
    user: Option<Arc<str>>,
    /// Credentials the cluster's own security verified instead (a native user, API key or
    /// access token, [`auth::native_authorization`]): the `Authorization` header the request
    /// runs with, so search-es authenticates and authorizes it as that principal.
    native_auth: Option<String>,
    /// A derived browser key the node verified: its identity, handed to search-es in place of
    /// the key ([`search_es::rest::Verified::Derived`]).
    derived: Option<Arc<search_es::xpack::security::derived::VerifiedKey>>,
    /// A linked remote cluster's request from roll itself ([`search_es::remote::links`]):
    /// the remote access it carries, the only copy search-es sees.
    link: Option<String>,
    /// The client named the cluster by its own address (its host label, or a node that serves
    /// only it): [`search_es::rest::EsRequest::own_address`].
    own_address: bool,
    /// When it started waiting for its permits: its latency is measured from here.
    since: Option<Instant>,
    /// A browser key's request: its running slot ([`crate::browser`]), given back when the
    /// lease ends.
    browser: Option<BrowserCharge>,
    /// It counts in [`Loaded::streaming`] now.
    streams: bool,
    /// Whether the request runs a search, when [`Lease::acquire_and_serve`] read it already
    /// ([`search_es::rest::OnDisconnect`]); `None`: [`Lease::run_charged`] reads it.
    searches: Option<bool>,
}

/// A request's node-wide slots: its running slot and, for a write, its slot of the writes'
/// share. search-es gives them back while the request waits on something outside the node (an
/// inference endpoint, up to `roll.inference.max_timeout`) and takes them again after, through
/// the same round-robin queues (`search_es::thread_pool::remote`), so tenants whose endpoints
/// are slow hold no slot another tenant's write needs. They end for good when the cluster has
/// answered ([`Slots::end`]).
struct Slots {
    node: Arc<Node>,
    cluster: Arc<str>,
    /// A write: it takes a slot of the writes' share before its running slot.
    writes: bool,
    held: Mutex<HeldSlots>,
}

#[derive(Default)]
struct HeldSlots {
    running: Option<FairPermit>,
    share: Option<FairPermit>,
    /// The cluster answered: nothing is taken again.
    ended: bool,
}

impl Slots {
    /// Takes them as a request is admitted, or again after a remote wait: the writes' share
    /// first, holding no running slot while it waits for one, then the running slot. Each is
    /// kept as soon as it's granted, so a request dropped meanwhile gives back what it took; one
    /// granted after the end, or while one is there already, goes back. One take at a time (at
    /// admission, then search-es's one take-back at a time per request), and what's held is read
    /// again before each acquire, so a request never queues twice.
    async fn take(&self) {
        let Some(fair) = &self.node.fair else { return };
        let needs = |at: fn(&HeldSlots) -> bool| {
            let h = self.held.lock();
            !h.ended && at(&h)
        };
        if self.writes
            && needs(|h| h.share.is_none())
            && let Some(w) = &self.node.fair_write
        {
            let p = w.acquire(&self.cluster).await;
            let spare = Self::keep(&mut self.held.lock(), |h| &mut h.share, p);
            drop(spare);
        }
        if needs(|h| h.running.is_none()) {
            let p = fair.acquire(&self.cluster).await;
            let spare = Self::keep(&mut self.held.lock(), |h| &mut h.running, p);
            drop(spare);
        }
    }

    /// Keeps `p` in its place unless the slots ended or one is there already: then it comes back,
    /// to be dropped outside the lock.
    fn keep(h: &mut HeldSlots, at: fn(&mut HeldSlots) -> &mut Option<FairPermit>, p: FairPermit) -> Option<FairPermit> {
        if h.ended || at(h).is_some() {
            return Some(p);
        }
        *at(h) = Some(p);
        None
    }

    /// Gives both back for good: the cluster has answered.
    fn end(&self) {
        let mut h = self.held.lock();
        h.ended = true;
        let given = (h.running.take(), h.share.take());
        drop(h);
        drop(given);
    }
}

impl search_es::thread_pool::NodeSlots for Slots {
    fn give_back(&self) {
        let mut h = self.held.lock();
        let given = (h.running.take(), h.share.take());
        drop(h);
        drop(given);
    }

    fn take_back(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if !self.held.lock().ended {
                self.take().await;
            }
        })
    }
}

/// A browser key's request, admitted with one token and a running slot.
struct BrowserCharge {
    id: String,
    /// The key's body cap (`limits.max_body_bytes`, 1 MiB by default).
    max_body: usize,
}

/// Counts a request in the cluster's queue for as long as it waits, however the wait ends
/// (granted, closed, or the request future dropped because the client went away).
struct Queued<'a>(&'a AtomicUsize);

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a streamed answer holds until its body ends or is dropped ([`Lease::hold`]).
struct Streaming {
    lease: Option<Lease>,
    kind: crate::metrics::Kind,
    status: u16,
    since: Instant,
}

impl Streaming {
    /// Records the stream's latency and gives the lease back (once).
    fn finish(&mut self) {
        if let Some(lease) = self.lease.take() {
            lease.loaded.metrics.record(std::time::SystemTime::now(), self.kind, self.status, Some(self.since.elapsed()));
            // Its tokens are counted by now (the body ended, or went before this). If its cluster was unloaded meanwhile (it went to
            // another node), nobody looks at this instance any more. (Pairs with the fence in `unload_inner`: one of the two sees what was counted.)
            std::sync::atomic::fence(Ordering::SeqCst);
            if lease.loaded.unloaded.load(Ordering::SeqCst) {
                lease.node.carry_over(&lease.loaded);
            }
        }
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        self.finish();
    }
}

/// A streamed body with what it holds: dropped together, the body first (fields go in this order). The body counts its tokens as it
/// goes, and `held` hands them on if the cluster was unloaded meanwhile ([`Streaming::finish`]): the other way round they'd be lost.
struct Held {
    body: search_es::rest::ByteStream,
    held: Streaming,
}

impl futures::Stream for Held {
    type Item = bytes::Bytes;

    fn poll_next(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<bytes::Bytes>> {
        let this = self.get_mut();
        let next = this.body.as_mut().poll_next(cx);
        // Ended: give the lease back now, not when the connection drops the body.
        if let std::task::Poll::Ready(None) = next {
            this.held.finish();
        }
        next
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(p) = self.permit.take() {
            // `max_in_flight` went down while this permit was out: retire it instead.
            let debt = &self.loaded.permit_debt;
            if debt.load(Ordering::SeqCst) > 0 && debt.try_update(Ordering::SeqCst, Ordering::SeqCst, |d| d.checked_sub(1)).is_ok() {
                p.forget();
            }
        }
        let counted = if self.streams { &self.loaded.streaming } else { &self.loaded.in_flight };
        counted.fetch_sub(1, Ordering::SeqCst);
        if let Some(b) = &self.browser {
            self.loaded.browser.leave(&b.id);
        }
    }
}

impl Lease {
    pub fn max_body_bytes(&self, node: &Node) -> usize {
        let cluster = self.loaded.spec().max_body_bytes.unwrap_or(node.cfg.max_body_bytes);
        // A browser key's own cap, under the cluster's.
        match &self.browser {
            Some(b) => cluster.min(b.max_body),
            None => cluster,
        }
    }

    /// Reserves `bytes` of the cluster's in-flight body budget, and the node's (from
    /// `Content-Length`, before the body is read); 429 like Elasticsearch's indexing pressure
    /// past either.
    pub fn reserve_body(&mut self, req: &EsRequest, bytes: usize) -> Result<(), Rejected> {
        self.reserve_more(req, bytes)
    }

    /// Adds `bytes` to the request's reservation (a chunked body's next frame, or a compressed
    /// body's output as it inflates); 429 past the budget, as [`Lease::reserve_body`].
    pub fn reserve_more(&mut self, req: &EsRequest, bytes: usize) -> Result<(), Rejected> {
        match self.loaded.bytes.grow(&mut self.bytes, bytes) {
            Ok(()) => Ok(()),
            Err(full) => Err(self.over_budget(req, full, self.bytes.bytes() + bytes)),
        }
    }

    /// The 429 for a body past the cluster's or the node's in-flight byte budget (`full`).
    pub fn over_budget(&self, req: &EsRequest, full: Full, bytes: usize) -> Rejected {
        Self::refused(&self.loaded, req);
        let Full { used, limit } = full;
        Rejected {
            error: EsError::too_many_requests(format!(
                "rejected execution of coordinating operation [coordinating_and_primary_bytes={used}, replica_bytes=0, all_bytes={used}, coordinating_operation_bytes={bytes}, max_coordinating_and_primary_bytes={limit}] for REST request [{} {}]",
                req.method,
                req.uri
            )),
            dialect: self.dialect,
        }
    }

    /// Moves the body reservation out (to grow it off the async task, e.g. while inflating
    /// on a blocking thread), with the budget it belongs to; give it back with
    /// [`Lease::put_reservation`].
    pub(crate) fn take_reservation(&mut self) -> (Reservation, Arc<ByteBudget>) {
        (std::mem::replace(&mut self.bytes, Reservation::none()), self.loaded.bytes.clone())
    }

    pub(crate) fn put_reservation(&mut self, r: Reservation) {
        self.bytes = r;
    }

    /// Takes the permits ([`Lease::acquire`]) and serves the request ([`Lease::serve`]). A write
    /// runs to its end even when its client goes away, as on Elasticsearch, which cancels only
    /// searches with their connection (`RestCancellableNodeClient`): it runs on a task of its own
    /// that holds the lease, so its cluster stays loaded (its `in_flight` count) and the write is
    /// made durable before the lease goes back. A search is still dropped with its client, which
    /// cancels it ([`search_es::rest::handle_shared`]), and so is anything else that only reads
    /// ([`search_es::rest::on_disconnect`]).
    pub async fn acquire_and_serve(mut self, req: EsRequest) -> EsResponse {
        let on = search_es::rest::on_disconnect(self.loaded.cluster.dialect, &req.method, &req.uri);
        self.searches = Some(on.searches);
        if !writes(&req) || on.stops {
            return self.acquire_then_serve(req).await;
        }
        let head = EsRequest { verified: None, own_address: false, method: req.method.clone(), uri: req.uri.clone(), headers: Vec::new(), body: bytes::Bytes::new() };
        let dialect = self.dialect;
        match tokio::spawn(self.acquire_then_serve(req)).await {
            Ok(resp) => resp,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            // The runtime is shutting down.
            Err(e) => search_es::rest::error_response(&EsError::internal(format!("the request was stopped: {e}")), &head, dialect),
        }
    }

    async fn acquire_then_serve(mut self, req: EsRequest) -> EsResponse {
        if let Err(r) = self.acquire(&req).await {
            return search_es::rest::error_response(&r.error, &req, r.dialect);
        }
        self.serve(req).await
    }

    /// Runs the request on its cluster ([`Lease::handle`]) and gives the lease back when it's
    /// answered, or, for an answer it streams, when the stream ends ([`Lease::hold`]).
    pub async fn serve(self, req: EsRequest) -> EsResponse {
        let kind = crate::metrics::Kind::of(&req.method, &req.uri);
        let head = EsRequest { verified: None, own_address: false, method: req.method.clone(), uri: req.uri.clone(), headers: Vec::new(), body: bytes::Bytes::new() };
        let since = self.since.unwrap_or_else(Instant::now);
        // What waited for its turn until now would begin after the others were told to end. Nothing of it is done.
        let mut resp = if self.loaded.leaving.load(Ordering::SeqCst) { self.moving(&head) } else { self.handle(req).await };
        if self.loaded.leaving.load(Ordering::SeqCst) && self.cut_by_a_move(&resp, &head) {
            resp = self.moving(&head);
        }
        if self.browser.is_some() && crate::browser::is_policy_refusal(resp.status, &resp.body) {
            self.browser_refused(crate::browser::Reason::Policy, None);
        }
        if resp.stream.is_none() {
            self.loaded.metrics.record(std::time::SystemTime::now(), kind, resp.status, Some(since.elapsed()));
            return resp;
        }
        self.hold(resp, &head, kind, since)
    }

    /// The answer of a request that ends because its cluster moves to another node.
    fn moving(&self, req: &EsRequest) -> EsResponse {
        let why = format!("cluster [{}] is moving to another node: ask again", self.loaded.name);
        search_es::rest::error_response(&EsError::new(503, "cluster_block_exception", why).with_header("Retry-After", "1"), req, self.dialect)
    }

    /// Whether `resp`, to `req`, is that of a search that was told to end, or of a part of it: with some of its shards or items done it's
    /// a 200 with too few hits. Not of a request that changes something, whose answer says how far it got.
    fn cut_by_a_move(&self, resp: &EsResponse, req: &EsRequest) -> bool {
        const CANCELLED: &[u8] = b"task_cancelled_exception";
        resp.stream.is_none()
            && (!writes(req) || search_es::rest::on_disconnect(self.dialect, &req.method, &req.uri).stops)
            && resp.body.windows(CANCELLED.len()).any(|w| w == CANCELLED)
    }

    /// A streamed answer (`_inference/…/_stream`) keeps the lease until its body ends or its
    /// client goes away: the cluster's concurrency permit and in-flight count, a browser key's
    /// running slot, and the request's byte reservation, grown by the stream's buffer
    /// ([`search_es::xpack::inference::stream::MAX_EVENT_BYTES`]; 429 when the cluster's budget
    /// can't take it, which closes the upstream request). The node-wide running slot goes back
    /// now: a stream waits on its upstream, it doesn't compute. Its latency is recorded when it
    /// ends.
    ///
    /// It doesn't keep the cluster from moving to another node ([`Node::hand_over`]): what a
    /// [`search_es::rest::Reply::Stream`] sends comes from its upstream alone, never from the
    /// cluster's indices or metadata.
    fn hold(mut self, mut resp: EsResponse, head: &EsRequest, kind: crate::metrics::Kind, since: Instant) -> EsResponse {
        self.end_slots();
        let Some(body) = resp.stream.take().and_then(|s| s.take()) else { return resp };
        if let Err(used) = self.loaded.bytes.grow(&mut self.bytes, search_es::xpack::inference::stream::MAX_EVENT_BYTES) {
            drop(body);
            let r = self.over_budget(head, used, self.bytes.bytes() + search_es::xpack::inference::stream::MAX_EVENT_BYTES);
            return search_es::rest::error_response(&r.error, head, r.dialect);
        }
        self.loaded.streaming.fetch_add(1, Ordering::SeqCst);
        self.loaded.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.streams = true;
        let held = Streaming { lease: Some(self), kind, status: resp.status, since };
        resp.stream = Some(search_es::rest::Streamed::new(Box::pin(Held { body, held })));
        resp
    }

    /// Runs the request on its cluster and makes its writes durable before answering (the
    /// caller records its metrics: [`Lease::serve`]).
    async fn handle(&self, mut req: EsRequest) -> EsResponse {
        use search_es::remote::links::REMOTE_ACCESS_HEADER;
        use search_es::rest::Verified;
        // Who authenticated is said only here, on the request in process (no header can say
        // it); only roll's own calls are a remote cluster's.
        req.verified = None;
        req.own_address = self.own_address;
        req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(REMOTE_ACCESS_HEADER));
        if let Some(a) = &self.link {
            req.headers.push((REMOTE_ACCESS_HEADER.to_string(), a.clone()));
        }
        if let Some(u) = &self.user {
            req.verified = Some(Verified::ClusterUser(u.clone()));
        } else if let Some(d) = &self.derived {
            // Verified once, here: the cluster runs it as what was verified, never the key again.
            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            req.verified = Some(Verified::Derived(d.clone()));
        } else if let Some(h) = &self.native_auth {
            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            req.headers.push(("authorization".to_string(), h.clone()));
        }
        self.run(req).await
    }

    /// Counts a refusal of an admitted browser key's request in the key's usage (`origin`: the
    /// page's).
    pub fn browser_refused(&self, why: crate::browser::Reason, origin: Option<&str>) {
        if let Some(b) = &self.browser {
            self.loaded.count_browser(&b.id, false, Some(why), None, origin);
        }
    }

    /// Counts a request the cluster's limits refused (429) in its metrics.
    fn refused(loaded: &Loaded, req: &EsRequest) {
        loaded.metrics.record(std::time::SystemTime::now(), crate::metrics::Kind::of(&req.method, &req.uri), 429, None);
    }

    /// Writes the async results a request changed to `.async-search` (a durable cluster): they
    /// must outlive an unload, which an Elasticsearch node never does. One atomic load when
    /// nothing changed. A failure is logged and retried with the next request or the unload.
    async fn sync_async_results(&self) {
        let cluster = &self.loaded.cluster;
        if cluster.xpack.results.has_changes()
            && let Err(e) = cluster.sync_async_results().await
        {
            tracing::warn!(cluster = &*self.loaded.name, error = %e.reason(), "storing async results failed");
        }
    }

    /// [`Lease::run_charged`], its CPU charged to the cluster's requests on every thread it
    /// runs on ([`Node::take_request_cpu`]).
    async fn run(&self, req: EsRequest) -> EsResponse {
        search_index::cpu::Charged::new(Some(self.loaded.cpu.clone()), self.run_charged(req)).await
    }

    async fn run_charged(&self, req: EsRequest) -> EsResponse {
        let loaded = &self.loaded;
        let searches = self.searches.unwrap_or_else(|| search_es::rest::searches(loaded.cluster.dialect, &req.method, &req.uri));
        loaded.requests.fetch_add(1, Ordering::Relaxed);
        let admitted = self.admitted.lock().take();
        let Some(data) = &loaded.data else {
            return search_es::rest::handle_shared_admitted(&loaded.cluster, req, searches, admitted, self.node_slots()).await;
        };
        if let Err(e) = data.ready(&loaded.cluster).await {
            // A shard whose WAL didn't replay must not be read or written yet.
            tracing::warn!(cluster = &*loaded.name, error = ?e, "recovering shards failed");
            return search_es::rest::error_response(&e.to_es(&loaded.name), &req, loaded.spec().dialect);
        }
        let flush = is_flush(&req);
        // Reads can't write (background tasks are the syncer's): nothing to make durable, and
        // a search never waits for the fsync of someone else's write.
        if !writes(&req) {
            // Only reads of async results can change them; only those keep what an error
            // response needs (no copy on the search path).
            let err_req = reads_async_results(&req.uri)
                .then(|| EsRequest { verified: None, own_address: false, method: req.method.clone(), uri: req.uri.clone(), headers: req.headers.clone(), body: bytes::Bytes::new() });
            let resp = search_es::rest::handle_shared_admitted(&loaded.cluster, req, searches, admitted, self.node_slots()).await;
            // A read that kept an async result longer (`keep_alive`) or opened a SQL cursor:
            // Elasticsearch answers once the new expiration is stored, so the read is
            // acknowledged like a write, and fails like one when that can't be made durable.
            if loaded.cluster.xpack.results.has_changes() {
                self.end_slots();
                let result = match loaded.cluster.sync_async_results().await {
                    Ok(()) => data.after_request(&loaded.cluster).await.map_err(|e| e.to_es(&loaded.name)),
                    Err(e) => Err(e),
                };
                if data.failed().is_some() {
                    self.node.spawn_force_unload(loaded);
                }
                if let Err(e) = result {
                    tracing::warn!(cluster = &*loaded.name, error = %e.reason(), "storing async results not acknowledged");
                    // A change of background work (an async search finishing) is retried by
                    // the next request or the unload; it doesn't fail an unrelated read.
                    if resp.status < 300
                        && let Some(r) = &err_req
                    {
                        return search_es::rest::error_response(&e, r, loaded.spec().dialect);
                    }
                }
            }
            return resp;
        }
        let err_req = EsRequest { verified: None, own_address: false, method: req.method.clone(), uri: req.uri.clone(), headers: req.headers.clone(), body: bytes::Bytes::new() };
        let resp = search_es::rest::handle_shared_admitted(&loaded.cluster, req, searches, admitted, self.node_slots()).await;
        self.end_slots();
        // Async results the request stored go to `.async-search`, acknowledged with it.
        self.sync_async_results().await;
        // Deployment assignments it started or stopped go to the cluster state (durable once
        // saved), as on Elasticsearch.
        let assignments = loaded.cluster.sync_ml_deployments(false).await;
        let mut result = data.after_request(&loaded.cluster).await;
        if result.is_ok() && flush && resp.status < 300 {
            // Only the shards this `_flush` targeted (search-es asked for them).
            result = data.commit_flushed(&loaded.cluster).await.map_err(|e| data.classify(e));
        }
        if data.failed().is_some() {
            self.node.spawn_force_unload(loaded);
        }
        match (result, assignments) {
            (Ok(()), Ok(())) => resp,
            (Ok(()), Err(e)) => {
                tracing::warn!(cluster = &*loaded.name, error = %e.reason(), "storing deployment assignments failed");
                if resp.status < 300 {
                    search_es::rest::error_response(&e, &err_req, loaded.spec().dialect)
                } else {
                    resp
                }
            }
            (Err(e), _) => {
                tracing::warn!(cluster = &*loaded.name, error = ?e, "write not acknowledged");
                search_es::rest::error_response(&e.to_es(&loaded.name), &err_req, loaded.spec().dialect)
            }
        }
    }

    /// The node's slots, for search-es to give back around remote waits.
    fn node_slots(&self) -> Option<Arc<dyn search_es::thread_pool::NodeSlots>> {
        self.slots.clone().map(|s| s as Arc<dyn search_es::thread_pool::NodeSlots>)
    }

    /// Gives the node's slots back for good (the cluster has answered).
    fn end_slots(&self) {
        if let Some(s) = &self.slots {
            s.end();
        }
    }

    /// Whether the concurrency permit is held.
    pub fn has_permit(&self) -> bool {
        self.permit.is_some()
    }

    /// Takes a concurrency permit, waiting in the cluster's queue if all are in use (429 when
    /// the queue is full too), then the slot of the thread pool the request runs on (queued
    /// there FIFO; a refusal is answered once the request is authenticated), then a node-wide
    /// running slot. Idempotent.
    pub async fn acquire(&mut self, req: &EsRequest) -> Result<(), Rejected> {
        if self.permit.is_some() {
            return Ok(());
        }
        self.since = Some(Instant::now());
        let loaded = self.loaded.clone();
        let sem = loaded.permits.clone();
        let permit = match sem.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                let max = loaded.spec().max_in_flight.max(1);
                let queued = Queued(&loaded.waiting);
                if loaded.waiting.fetch_add(1, Ordering::SeqCst) >= max {
                    drop(queued);
                    Self::refused(&loaded, req);
                    return Err(Rejected {
                        error: EsError::too_many_requests(format!(
                            "rejected execution of REST request [{} {}]: cluster [{}] has [{max}] requests in flight and [{max}] queued",
                            req.method,
                            req.uri,
                            loaded.spec().name
                        )),
                        dialect: self.dialect,
                    });
                }
                let p = sem.acquire_owned().await;
                drop(queued);
                p.map_err(|_| Rejected { error: EsError::internal("cluster closed"), dialect: self.dialect })?
            }
        };
        let pool = search_es::thread_pool::pool_for(&loaded.cluster, &req.method, &req.uri);
        if let Some(pool) = pool {
            let admitted = pool.admit().await;
            *self.admitted.lock() = Some(admitted);
        }
        let writes = pool.is_some_and(|p| p.name == search_es::thread_pool::PoolName::Write);
        if self.node.fair.is_some() {
            let slots = Arc::new(Slots { node: self.node.clone(), cluster: loaded.name.clone(), writes, held: Mutex::new(HeldSlots::default()) });
            // Kept before it waits: a request dropped meanwhile gives back what it took.
            self.slots = Some(slots.clone());
            slots.take().await;
        }
        self.permit = Some(permit);
        Ok(())
    }
}

/// A cluster's node id: stable across wakes (Elasticsearch keeps it in the data path), so ids
/// clients hold (task ids, `_nodes/<id>`) stay valid; derived from the cluster name, as tenants
/// see one node whichever host serves them.
pub fn stable_node_id(cluster: &str) -> String {
    use base64::Engine;
    use roll_crypto::sha2::Digest;
    let h = roll_crypto::sha2::Sha256::new().chain_update(b"roll-search-node\0").chain_update(cluster.as_bytes()).finalize();
    let mut b: [u8; 16] = h[..16].try_into().expect("32-byte digest");
    // A version-4 UUID's layout, like Elasticsearch's `UUIDs.randomBase64UUID`.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn is_flush(req: &EsRequest) -> bool {
    let path = req.uri.split('?').next().unwrap_or("");
    let path = path.trim_end_matches('/');
    matches!(req.method.as_str(), "POST" | "GET") && (path == "/_flush" || path.ends_with("/_flush"))
}

/// Whether a request may change what its cluster holds, so its answer waits until that is
/// durable: everything but reads (`GET`, `HEAD`, [`is_read_only_post`]), and `_flush`.
fn writes(req: &EsRequest) -> bool {
    is_flush(req) || !(matches!(req.method.as_str(), "GET" | "HEAD") || is_read_only_post(req))
}

/// A `POST` that only reads (searches with a body): `_search`, `_msearch`, `_count`, `_mget`,
/// `_field_caps`, `_termvectors`, `_mtermvectors`, `_explain/<id>`, `_validate/query`,
/// `_search/scroll`, `_search/template`, `_msearch/template`, `_rank_eval`. None of them logs an
/// operation or changes the cluster state, so none needs an acknowledgement from the WAL.
fn is_read_only_post(req: &EsRequest) -> bool {
    if req.method != "POST" {
        return false;
    }
    let path = req.uri.split('?').next().unwrap_or("").trim_end_matches('/');
    // `POST /i/_doc/_search` indexes a document with the id `_search`.
    if path.split('/').any(|s| matches!(s, "_doc" | "_create" | "_update" | "_bulk")) {
        return false;
    }
    let mut segs = path.rsplit('/');
    let last = segs.next().unwrap_or("");
    let prev = segs.next().unwrap_or("");
    matches!(last, "_search" | "_msearch" | "_count" | "_mget" | "_field_caps" | "_termvectors" | "_mtermvectors" | "_rank_eval")
        || matches!((prev, last), ("_search", "scroll" | "template") | ("_msearch", "template") | ("_validate", "query"))
        || matches!(prev, "_explain" | "_termvectors")
}

/// Whether a read may change stored async results: async search, EQL, ES|QL and SQL reads
/// (a `keep_alive` extension, a new SQL cursor).
fn reads_async_results(uri: &str) -> bool {
    let path = uri.split('?').next().unwrap_or("");
    path.split('/').any(|s| matches!(s, "_async_search" | "_eql" | "_query" | "_sql"))
}

/// Why a request was turned away before reaching its cluster.
#[derive(Debug)]
pub struct Rejected {
    pub error: EsError,
    pub dialect: Dialect,
}

/// Why [`Node::enter_from`] turned a request away.
#[derive(Debug)]
pub enum Refused {
    /// The cluster's IP allowlist doesn't admit the request's origin: answered with
    /// [`crate::allow::REFUSED_BODY`], before its credentials are looked at.
    Filtered,
    Rejected(Rejected),
    /// A browser key's rate limit ([`crate::browser`]): answered 429 with `Retry-After`.
    Throttled(Rejected, u64),
}

/// A browser key's request, as admitted: its key, its limits, and for a key derived from it
/// with a `user`, that user and its rate per minute ([`crate::browser`]).
struct BrowserAuth {
    id: String,
    limit: crate::browser::KeyLimit,
    user: Option<(String, u64)>,
    /// A derived key's verified identity ([`search_es::rest::Verified::Derived`]): the cluster
    /// runs the request as it without verifying the key again.
    derived: Option<Arc<search_es::xpack::security::derived::VerifiedKey>>,
}

/// What a browser key `p` authenticated as may do on `loaded` (`Ok(None)`: not a browser key):
/// its id and rate limit. `Err`: a browser key of another cluster, which a branch (or a
/// point-in-time branch from before a revoke) copied with its security: refused as an unknown
/// key; or (`Err(Some(key id))`) a derived key sent from a page it doesn't name, or naming one
/// the cluster's CORS doesn't allow (that would widen its parent).
fn browser_key(loaded: &Loaded, p: &search_es::xpack::security::Principal, req: &EsRequest) -> Result<Option<BrowserAuth>, Option<String>> {
    let search_es::xpack::security::AuthKind::ApiKey(k) = &p.kind else { return Ok(None) };
    // A derived key's parent is always a browser key (`derived::authenticate` checks it).
    let not_browser = if k.derived.is_some() { Err(None) } else { Ok(None) };
    let Some(meta) = search_es::xpack::security::api_keys::metadata(&loaded.cluster, &k.id) else { return not_browser };
    let Some(b) = meta.get(crate::browser::METADATA) else { return not_browser };
    let spec = loaded.spec();
    match (b.get("cluster").and_then(|v| v.as_str()), spec.catalog_id.as_deref()) {
        (Some(made_for), Some(id)) if made_for == id => {}
        _ => return Err(None),
    }
    let Some(limit) = key_limit(loaded, &k.id) else { return not_browser };
    let mut user = None;
    if let Some(d) = &k.derived {
        if !d.origins.is_empty() {
            let refused = || Err(Some(k.id.clone()));
            let mut origins = Vec::with_capacity(d.origins.len());
            for o in &d.origins {
                let Ok(o) = crate::cors::normalize_origin(o) else { return refused() };
                if !spec.cors.as_ref().is_some_and(|c| c.allows(&o, None)) {
                    return refused();
                }
                origins.push(o);
            }
            // Only a browser sends `Origin`: curl and servers aren't bound by it, as by CORS.
            if let Some(o) = req.header("origin")
                && !origins.iter().any(|a| a == o)
            {
                return refused();
            }
        }
        user = d.user.clone().map(|u| (u, search_es::xpack::security::derived::user_share(limit.per_minute, d.per_minute)));
    }
    let derived = k.derived.as_deref().map(|d| Arc::new(search_es::xpack::security::derived::VerifiedKey { key: k.id.clone(), auth: d.clone() }));
    Ok(Some(BrowserAuth { id: k.id.clone(), limit, user, derived }))
}

/// Counts a browser key's request its cluster turned away before admitting it
/// ([`crate::browser::Usage`]): `browser`, what [`browser_key`] said of the principal the
/// credentials authenticated as (`None`: they didn't: an expired, revoked or wrongly signed key,
/// counted under the key it names when that is one of the cluster's browser keys). Roll's own
/// requests aren't counted.
fn count_browser_refusal(loaded: &Loaded, presented: &Presented, claim: Option<&auth::Claim>, browser: Option<Result<Option<BrowserAuth>, Option<String>>>, req: &EsRequest, origin: Origin) {
    use crate::browser::Reason;
    if matches!(origin, Origin::Internal) {
        return;
    }
    let (id, why) = match browser {
        Some(Err(Some(id))) => (id, Reason::Origin),
        Some(_) => return,
        None => {
            let named = match presented {
                Presented::ApiKey { .. } => claim.and_then(|c| c.api_key_id.clone()),
                Presented::Derived(token) => search_es::xpack::security::derived::claimed_parent(token),
                _ => None,
            };
            let Some(id) = named else { return };
            let ours = search_es::xpack::security::api_keys::metadata(&loaded.cluster, &id)
                .and_then(|m| m.get(crate::browser::METADATA)?.get("cluster")?.as_str().map(str::to_string))
                .is_some_and(|made_for| loaded.spec().catalog_id.as_deref() == Some(made_for.as_str()));
            if !ours {
                return;
            }
            (id, Reason::Invalid)
        }
    };
    loaded.count_browser(&id, true, Some(why), None, req.header("origin"));
}

/// Browser key `key_id`'s body cap: its `limits.max_body_bytes`, else
/// [`crate::browser::DEFAULT_MAX_BODY_BYTES`].
fn browser_body_cap(loaded: &Loaded, key_id: &str) -> usize {
    let meta = search_es::xpack::security::api_keys::metadata(&loaded.cluster, key_id);
    let n = meta.as_ref().and_then(|m| m.get(crate::browser::METADATA)).and_then(|b| b.get("limits")).and_then(|l| l.get("max_body_bytes")).and_then(|v| v.as_i64());
    let n = n.and_then(|n| u64::try_from(n).ok()).filter(|n| (1..=crate::browser::MAX_BODY_BYTES).contains(n)).unwrap_or(crate::browser::DEFAULT_MAX_BODY_BYTES);
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// Browser key `key_id`'s limits, from its `metadata.roll_browser` (`None`: not a browser key).
fn key_limit(loaded: &Loaded, key_id: &str) -> Option<crate::browser::KeyLimit> {
    let meta = search_es::xpack::security::api_keys::metadata(&loaded.cluster, key_id)?;
    let b = meta.get(crate::browser::METADATA)?;
    let n = |section: &str, f: &str| b.get(section).and_then(|r| r.get(f)).and_then(|v| v.as_i64());
    Some(crate::browser::KeyLimit::new(n("rate_limit", "per_minute"), n("rate_limit", "per_ip_per_minute"), n("limits", "max_concurrent")))
}

/// Charges browser keys' items ([`search_es::xpack::security::browser::charge_items`]) to the
/// loaded cluster's limiter.
struct Charger {
    node: std::sync::Weak<Node>,
    name: String,
}

impl search_es::xpack::security::browser::ItemCharge for Charger {
    fn charge(&self, key_id: &str, user: search_es::xpack::security::browser::User<'_>, client: Option<std::net::IpAddr>, n: u64) -> Result<(), u64> {
        let Some(l) = self.node.upgrade().and_then(|node| node.get_loaded(&self.name)) else { return Ok(()) };
        let Some(limit) = key_limit(&l, key_id) else { return Ok(()) };
        let ceiling = l.spec().browser_per_minute.unwrap_or(crate::browser::DEFAULT_CLUSTER_PER_MINUTE);
        let user = user.map(|(u, asked)| (u, search_es::xpack::security::derived::user_share(limit.per_minute, asked)));
        l.browser.check(key_id, client, user, limit, ceiling, n).map_err(|(wait, why)| {
            l.count_browser(key_id, false, Some(why), user.map(|(u, _)| u), None);
            wait
        })
    }

    fn refund(&self, key_id: &str, user: search_es::xpack::security::browser::User<'_>, client: Option<std::net::IpAddr>) {
        let Some(l) = self.node.upgrade().and_then(|node| node.get_loaded(&self.name)) else { return };
        if let Some(limit) = key_limit(&l, key_id) {
            l.browser.refund(key_id, client, user.map(|(u, _)| u), limit, 1);
        }
    }
}

/// The `http.cors.*` node settings a cluster shows for its spec (none with CORS off).
fn http_settings(spec: &ClusterSpec) -> Vec<(String, String)> {
    spec.cors.as_ref().map(|c| c.settings()).unwrap_or_default()
}

impl From<Rejected> for Refused {
    fn from(r: Rejected) -> Refused {
        Refused::Rejected(r)
    }
}

const WWW_AUTHENTICATE: [&str; 3] = ["Basic realm=\"security\", charset=\"UTF-8\"", "Bearer realm=\"security\"", "ApiKey"];

/// How often a held lease is renewed. Acknowledgements stop `0.8 × ttl` after a renewal was
/// sent; a cluster that joins the renewer between two of its rounds waits up to one period
/// for its first, so renewing every `ttl / 6` leaves a renewal `0.47 × ttl` to complete even
/// then (a slow store, a loaded machine).
pub fn lease_renew_period(ttl: Duration) -> Duration {
    ttl / 6
}

/// The deadline a renewal sent at `sent` gives acknowledgements.
fn lease_deadline(sent: Instant, ttl: Duration) -> Instant {
    sent + ttl.mul_f64(0.8)
}

/// Renews `cluster`'s lease once, moving `deadline` on; an error once the lease is lost (a
/// failing store is only logged: the deadline then runs out on its own).
async fn renew_lease(leases: &dyn Leases, cluster: &str, node: &str, epoch: u64, ttl: Duration, deadline: &Mutex<Option<Instant>>) -> Result<(), anyhow::Error> {
    let sent = Instant::now();
    match leases.renew(cluster, node, epoch, ttl).await {
        Ok(true) => {
            *deadline.lock() = Some(lease_deadline(sent, ttl));
            Ok(())
        }
        Ok(false) => {
            let e = EsError::new(503, "cluster_block_exception", format!("cluster [{cluster}] lost its lease while waking up"));
            Err(anyhow::Error::new(OpenError { error: e, source: anyhow::anyhow!("cluster [{cluster}]: lease (epoch {epoch}) lost while loading") }))
        }
        Err(e) => {
            tracing::warn!(cluster, error = %e, "renewing the lease of a cluster waking up failed");
            Ok(())
        }
    }
}

/// Keeps `cluster`'s lease renewed while a wake runs (every [`lease_renew_period`] after the
/// last renewal sent), recording each new deadline in `deadline`. Returns only once the lease
/// is lost.
async fn keep_lease(leases: &dyn Leases, cluster: &str, node: &str, epoch: u64, ttl: Duration, deadline: &Mutex<Option<Instant>>) -> anyhow::Error {
    loop {
        let last_sent = deadline.lock().map_or_else(Instant::now, |d| d - ttl.mul_f64(0.8));
        tokio::time::sleep_until((last_sent + lease_renew_period(ttl)).into()).await;
        if let Err(e) = renew_lease(leases, cluster, node, epoch, ttl, deadline).await {
            return e;
        }
    }
}

/// Whether there is such a cluster, and whose, can't be told just now: never that the credentials are wrong.
fn unread(cluster: &str, e: &anyhow::Error) -> Rejected {
    tracing::debug!(cluster, error = %format!("{e:#}"), "looking up a cluster");
    let error = EsError::new(503, "cluster_block_exception", format!("cluster [{cluster}] can't be looked up just now: try again"));
    Rejected { error, dialect: Dialect::Elasticsearch }
}

/// The user a verified claim authenticates: its credential's user, else the cluster's owner.
fn authenticated_user(c: &auth::Claim) -> Arc<str> {
    Arc::from(c.user.as_deref().unwrap_or("elastic"))
}

/// Marks an in-process request of roll's control plane that only manages a cluster (its keys,
/// roles, users, settings, remotes): it runs past the cluster's spend cap. Honoured only from
/// [`Origin::Internal`] and never from a linked cluster; the control plane strips it from what a
/// person sends.
pub const UNBILLED_HEADER: &str = "X-Roll-Search-Unbilled";

/// Whether `resp` is a refusal of [`spend_cap`] (the cap lasts: sending it again won't help).
pub fn is_spend_cap(resp: &EsResponse) -> bool {
    resp.status == 429 && names_spend_cap(&resp.body)
}

fn names_spend_cap(body: &[u8]) -> bool {
    body.windows(b"\"spend_cap\"".len()).any(|w| w == b"\"spend_cap\"")
}

/// Whether a request is billable work refused at a spend cap when roll itself sends it: anything
/// but a read that runs nothing its caller sizes ([`search_es::rest::reads_only`]: a listed
/// read, so a GET that executes a script or simulates a pipeline is billable), or a delete (which
/// only lowers what the cluster stores).
pub fn billable(dialect: Dialect, method: &str, uri: &str) -> bool {
    !(method.eq_ignore_ascii_case("DELETE") || search_es::rest::reads_only(dialect, method, uri))
}

fn too_many_passwords(later: crate::passwords::Later, dialect: Dialect) -> Refused {
    Refused::Throttled(Rejected { error: EsError::too_many_requests("too many passwords are being checked, try again later"), dialect }, later.0)
}

/// A cluster at its spend cap takes no billable work ([`ClusterSpec::spend_capped`]), checked
/// before it wakes: every request of its clients and of clusters linked to it is refused with 429
/// and why, and roll's own in-process requests are refused when [`billable`] unless they only
/// manage it ([`UNBILLED_HEADER`]). `verified`: the request's credentials were checked; one whose
/// weren't (a key a sleeping cluster would check once loaded) is refused as for a cluster that
/// doesn't exist, so nobody learns of a cluster, its cap or its id without its secret.
fn spend_cap(spec: &ClusterSpec, req: &EsRequest, origin: Origin, linked: bool, verified: bool, failed: impl FnOnce() -> Rejected) -> Result<(), Refused> {
    let Some(why) = &spec.spend_capped else { return Ok(()) };
    if matches!(origin, Origin::Internal) && !linked && (req.header(UNBILLED_HEADER).is_some() || !billable(spec.dialect, &req.method, &req.uri)) {
        return Ok(());
    }
    if !verified {
        return Err(failed().into());
    }
    Err(Rejected { error: EsError::too_many_requests(why.clone()).with_meta("reason_code", "spend_cap"), dialect: spec.dialect }.into())
}

fn unauthorized(reason: String) -> EsError {
    EsError::security(401, reason).with_header_values("WWW-Authenticate", WWW_AUTHENTICATE.iter().map(|s| s.to_string()).collect())
}

const ANONYMOUS_REFUSED: &str = "unable to authenticate with provided credentials and anonymous access is not allowed for this request";

/// Elasticsearch's 401 for a malformed `Authorization` header.
fn malformed(m: auth::Malformed) -> EsError {
    match m {
        auth::Malformed::BasicEncoding(why) => unauthorized("invalid basic authentication header encoding".into()).caused_by(EsError::illegal_argument(why)),
        auth::Malformed::BasicValue => unauthorized("invalid basic authentication header value".into()),
        auth::Malformed::ApiKey(why) => unauthorized(ANONYMOUS_REFUSED.into()).with_meta("additional_unsuccessful_credentials", format!("API key: {why}")),
    }
}

/// A wake refused because the cluster is another node's now or this one is stopping, with what the
/// client should see. Any other failure isn't one: who wakes clusters for their jobs tells them apart.
#[derive(Debug)]
pub struct OpenError {
    pub error: EsError,
    pub source: anyhow::Error,
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.source)
    }
}

impl std::error::Error for OpenError {}

/// Hands freed memory back to the OS (when mimalloc is the allocator, as in rolld and
/// search-dev; harmless otherwise).
fn release_memory() {
    unsafe { libmimalloc_sys::mi_collect(true) };
}

impl Node {
    /// What reindex from remote may use on this node ([`search_es::api::remote::RemoteNode`]).
    pub fn reindex(&self) -> &Arc<search_es::api::remote::RemoteNode> {
        &self.reindex
    }

    /// Whether `cluster` reads the node's `service_tokens` file ([`FILE_SERVICE_TOKEN_CLUSTERS`]).
    fn reads_file_service_tokens(&self, cluster: &str) -> bool {
        self.cfg.default_cluster.is_some()
            || self.cfg.node_settings.iter().rev().find(|(k, _)| k == FILE_SERVICE_TOKEN_CLUSTERS).is_some_and(|(_, v)| v.split(',').any(|c| c.trim() == cluster))
    }

    pub fn new(catalog: Arc<dyn Catalog>, stores: Arc<dyn StoreProvider>, cfg: NodeConfig) -> Arc<Node> {
        Node::with_hooks(catalog, stores, cfg, Arc::new(NoHooks))
    }

    pub fn with_hooks(catalog: Arc<dyn Catalog>, stores: Arc<dyn StoreProvider>, cfg: NodeConfig, hooks: Arc<dyn LifecycleHooks>) -> Arc<Node> {
        if stores.data().is_none() && !cfg.unload_memory_only && (cfg.idle_unload.is_some() || cfg.memory_budget.is_some()) {
            tracing::warn!(
                "the store provider keeps documents only in memory (StoreProvider::data is None): clusters holding documents will not be unloaded when idle or over the memory budget"
            );
        }
        let running = match cfg.max_running {
            0 => std::thread::available_parallelism().map_or(2, |n| n.get() * 2),
            n => n,
        };
        let audit = crate::audit::AuditLogs::new(stores.data(), cfg.audit.clone());
        let request_memory = search_es::breaker::Breakers::node_budget(cfg.memory_budget);
        let node_limit = request_memory.limit();
        let cache_limit = cfg.cache_memory.unwrap_or(node_limit / 50).min(node_limit);
        request_memory.set_limit(node_limit - cache_limit);
        let cache_memory = search_es::breaker::MemoryBudget::new(cache_limit);
        // Reindex from remote's own budgets are part of the node's: children of it.
        let reindex = search_es::api::remote::RemoteNode::from_settings_under(&cfg.node_settings, Some(request_memory.clone()));
        Arc::new(Node {
            audit,
            request_memory,
            cache_memory,
            body_bytes: ByteBudget::new(cfg.max_in_flight_bytes.unwrap_or(usize::MAX)),
            analysis: search_index::buffer::AnalysisBudget::new(cfg.analysis_limit()),
            merges: {
                // Merges' memory: an eighth of the node's budget before extra merges wait (own
                // and forced ones count, and are charged to their cluster's resident memory).
                let mut l = search_index::merge::budget::MergeLimits::for_node();
                l.pool = cfg.merge_threads.unwrap_or(l.pool);
                l.memory = usize::try_from(node_limit / 8).unwrap_or(usize::MAX);
                search_index::merge::budget::MergeBudget::new(l)
            },
            reindex,
            connector_slots: search_es::slots::Slots::new(search_es::xpack::entsearch::sync::SLOTS),
            catalog,
            stores,
            fair: (running != usize::MAX).then(|| FairScheduler::new(running)),
            // One slot can't be split: then writes and searches share it. Two at least where half
            // the slots allow it, so one cluster's writes always leave another a slot (a 2-vCPU
            // node: 4 running, 2 for writes, as before writes were work-conserving).
            fair_write: (running != usize::MAX && running >= 2).then(|| FairScheduler::new((running / 4).max(2).min(running / 2))),
            passwords: Default::default(),
            cfg,
            hooks,
            clusters: parking_lot::RwLock::new(HashMap::new()),
            reaper: AtomicBool::new(false),
            reaper_wanted: AtomicBool::new(false),
            residency: Arc::new(tokio::sync::Notify::new()),
            renewer: AtomicBool::new(false),
            epoch: Instant::now(),
            transitions: Mutex::new(HashMap::new()),
            leases: OnceLock::new(),
            pending_specs: Mutex::new(HashMap::new()),
            unmetered: Mutex::new(HashMap::new()),
            unmetered_tokens: Mutex::new(HashMap::new()),
            unmetered_cpu: Mutex::new(HashMap::new()),
            capped_keys: Mutex::new(HashMap::new()),
            unobserved: Mutex::new(HashMap::new()),
            reaper_kick: Arc::new(tokio::sync::Notify::new()),
            tasks: Arc::new(TaskCount::default()),
            shutting_down: AtomicBool::new(false),
            wakes: AtomicU64::new(0),
            unloads: AtomicU64::new(0),
        })
    }

    /// Clusters are owned through `leases` (multi-node). Set before the first request.
    pub fn set_leases(&self, leases: Arc<dyn Leases>) {
        let _ = self.leases.set(leases);
    }

    /// The domain clusters are reached under (`<cluster>.<domain>`), if any.
    pub fn domain(&self) -> Option<&str> {
        self.cfg.domain.as_deref()
    }

    /// The node's identity in leases.
    pub fn node_id(&self) -> &str {
        self.cfg.node_id.as_deref().unwrap_or(&self.cfg.node_name)
    }

    /// The node-wide fair scheduler, if any.
    pub fn scheduler(&self) -> Option<&Arc<FairScheduler>> {
        self.fair.as_ref()
    }

    /// The writes' share of the node-wide slots (a quarter of them), if any.
    pub fn write_scheduler(&self) -> Option<&Arc<FairScheduler>> {
        self.fair_write.as_ref()
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    async fn transition<'a>(&'a self, name: &'a str) -> Transition<'a> {
        let m = self.transitions.lock().entry(name.to_string()).or_default().clone();
        let mut t = Transition { node: self, name, guard: None };
        t.guard = Some(m.lock_owned().await);
        t
    }

    /// Number of transition locks held or awaited (they are dropped when free).
    pub fn transition_locks(&self) -> usize {
        self.transitions.lock().len()
    }

    /// Background tasks running for the node's clusters (idle reaper, lease renewal, WAL
    /// syncers, flushes). Zero whenever no cluster is loaded.
    pub fn background_tasks(&self) -> usize {
        self.tasks.get()
    }

    /// Names of the loaded clusters.
    /// The merge budget the node's persistent shards share.
    pub fn merge_budget(&self) -> &Arc<search_index::merge::budget::MergeBudget> {
        &self.merges
    }

    pub fn loaded(&self) -> Vec<String> {
        let map = self.clusters.read();
        map.iter().filter(|(_, s)| s.initialized()).map(|(k, _)| k.clone()).collect()
    }

    /// Cancels every cancellable task of every loaded cluster (running searches, by-query
    /// runs): what a stopping node does with work it won't wait for. Returns how many it
    /// cancelled.
    pub fn cancel_tasks(&self) -> usize {
        self.clusters.read().values().filter_map(|s| s.get()).map(|l| l.cluster.tasks.cancel_all()).sum()
    }

    pub fn get_loaded(&self, name: &str) -> Option<Arc<Loaded>> {
        self.clusters.read().get(name).and_then(|s| s.get().cloned())
    }

    /// Cross-cluster replication: a leader shipped operations of its index `leader_index_uuid`,
    /// and cluster `name` follows it. Its follower indices of it look now, when the cluster is
    /// loaded here; otherwise nothing (its owner is elsewhere, and its fallback poll looks).
    pub fn follow_notified(&self, name: &str, leader_index_uuid: &str) {
        if let Some(l) = self.get_loaded(name)
            && let Some(d) = l.data.as_ref()
        {
            d.follow_notified(&l.cluster, leader_index_uuid);
        }
    }

    /// Loads (or returns the loaded) cluster described by `spec`.
    pub async fn open(self: &Arc<Self>, spec: ClusterSpec) -> anyhow::Result<Arc<Loaded>> {
        let name = spec.name.clone();
        loop {
            if self.shutting_down.load(Ordering::SeqCst) {
                anyhow::bail!(OpenError { error: EsError::new(503, "node_closed_exception", "node is shutting down"), source: anyhow::anyhow!("node is shutting down") });
            }
            let existing = self.clusters.read().get(&name).cloned();
            let slot = match existing {
                Some(s) => s,
                None => self.clusters.write().entry(name.clone()).or_default().clone(),
            };
            let node = self.clone();
            let spec2 = spec.clone();
            let mut initialized_here = false;
            let loaded = slot
                .get_or_try_init(|| async {
                    initialized_here = true;
                    let cluster_name = spec2.name.clone();
                    let _t = node.transition(&cluster_name).await;
                    node.load(spec2).await
                })
                .await;
            let loaded = match loaded {
                Ok(l) => l.clone(),
                Err(e) => {
                    // Don't leave an empty slot behind, unless another opener is still on it.
                    let mut map = self.clusters.write();
                    if map.get(&name).is_some_and(|s| Arc::ptr_eq(s, &slot) && !s.initialized() && Arc::strong_count(s) == 2) {
                        map.remove(&name);
                        self.pending_specs.lock().remove(&name);
                    }
                    return Err(e);
                }
            };
            if initialized_here {
                // Only the opener that published the instance: updates that saw the slot
                // still loading are in `pending_specs` by now (both sides hold the map lock).
                self.apply_pending_spec(&loaded);
                let spec = loaded.spec();
                if spec.max_resident_bytes.is_some() || spec.idle_unload.is_some() {
                    // After publishing: a reaper stopping meanwhile saw the slot loaded or
                    // cleared this before it is set again.
                    self.reaper_wanted.store(true, Ordering::SeqCst);
                    // A reaper on the long idle tick re-plans for this budget or timeout.
                    self.reaper_kick.notify_waiters();
                }
            }
            if loaded.closed.load(Ordering::SeqCst) {
                // Being unloaded: `unload` flips `closed` and removes the slot in one critical
                // section of the map lock (or backs off and clears it), so waiting for the lock
                // and looking again finds either a fresh slot or this one reopened.
                drop(self.clusters.read());
                tokio::task::yield_now().await;
                continue;
            }
            if initialized_here {
                // Pairs with the reaper's and renewer's stop decisions (taken under the write lock).
                drop(self.clusters.read());
            }
            self.ensure_reaper();
            if loaded.lease.is_some() {
                self.ensure_renewer();
            }
            return Ok(loaded);
        }
    }

    /// Wakes a cluster (under its transition lock).
    async fn load(self: &Arc<Self>, spec: ClusterSpec) -> anyhow::Result<Arc<Loaded>> {
        let started = Instant::now();
        if self.cfg.memory_budget.is_some() {
            // Room for the newcomer: least recently used clusters go first.
            // (No per-cluster commits here: they'd delay the wake; the reaper does them.)
            self.enforce_memory_with(WAKE_ROOM, false).await;
        }
        let name = spec.name.clone();
        let data_store = self.stores.data();
        // Ownership first: everything below writes under the lease's epoch.
        let mut held = None;
        let mut deadline = None;
        if let Some(leases) = self.leases.get() {
            let ttl = self.cfg.lease_ttl;
            let sent = Instant::now();
            match leases.acquire(&name, self.node_id(), ttl).await? {
                Ok(epoch) => {
                    held = Some(HeldLease { epoch });
                    deadline = Some(lease_deadline(sent, ttl));
                }
                Err(owner) => {
                    let e = EsError::new(503, "cluster_block_exception", format!("cluster [{name}] is served by node [{}]", owner.node))
                        .with_header_values(OWNER_HEADER, vec![owner.node.clone()]);
                    anyhow::bail!(OpenError { error: e, source: anyhow::anyhow!("cluster [{name}] is owned by node [{}] (epoch {})", owner.node, owner.epoch) });
                }
            }
            if let Some(store) = &data_store
                && !leases.store_epochs()
            {
                store.set_epoch(&name, held.map_or(0, |h| h.epoch));
            }
        }
        let release_lease = |node: Arc<Node>, name: String, held: Option<HeldLease>| async move {
            if let (Some(l), Some(h)) = (node.leases.get(), held) {
                let _ = l.release(&name, node.node_id(), h.epoch).await;
            }
        };
        let r = match (self.leases.get(), held) {
            (Some(leases), Some(h)) => {
                // A wake can outlast the lease (a long WAL replay): keep it renewed meanwhile,
                // so the cluster comes up with a fresh deadline instead of losing its lease on
                // its first acknowledgement.
                let renewed = Mutex::new(deadline);
                let load = self.load_inner(&spec, data_store, deadline, h.epoch);
                let ttl = self.cfg.lease_ttl;
                let keep = keep_lease(leases.as_ref(), &name, self.node_id(), h.epoch, ttl, &renewed);
                tokio::pin!(load, keep);
                let lost = tokio::select! {
                    r = &mut load => Ok(r),
                    lost = &mut keep => Err(lost),
                };
                let mut r = match lost {
                    Ok(r) => r,
                    // Finish the load (it isn't cancellation safe) and drop what it built.
                    Err(lost) => load.await.and_then(|_| Err(lost)),
                };
                // The renewer may run its next round only a period from now: a lease last
                // renewed longer ago than that is renewed before the cluster serves anything.
                let stale = renewed.lock().is_some_and(|d| d - ttl.mul_f64(0.8) + lease_renew_period(ttl) <= Instant::now());
                if r.is_ok()
                    && stale
                    && let Err(lost) = renew_lease(leases.as_ref(), &name, self.node_id(), h.epoch, ttl, &renewed).await
                {
                    r = Err(lost);
                }
                if let Ok((_, _, Some(data), _)) = &r {
                    data.set_lease_deadline(*renewed.lock());
                }
                r
            }
            _ => self.load_inner(&spec, data_store, deadline, 0).await,
        };
        // The catalog may have changed since the request that started this wake read it (a
        // password rotated, limits changed): take the current description. Later changes find
        // the slot loading and wait in `pending_specs`.
        let spec = match (&r, self.cfg.default_cluster.is_none()) {
            (Ok(_), true) => match self.catalog.lookup(&name).await {
                Ok(Some(fresh)) => ClusterSpec { dialect: spec.dialect, destructive_requires_name: spec.destructive_requires_name, ..fresh },
                Ok(None) | Err(_) => spec,
            },
            _ => spec,
        };
        let (cluster, meta, data, recovery) = match r {
            Ok(x) => x,
            Err(e) => {
                release_lease(self.clone(), name.clone(), held).await;
                self.stores.release(&name).await;
                return Err(e);
            }
        };
        let _ = cluster.xpack.password_turns.set(Box::new(crate::passwords::OfCluster { all: self.passwords.clone(), cluster: name.as_str().into() }));
        // The cap as the catalog has it now decides whether its jobs run.
        cluster.jobs.hold(&cluster, spec.spend_capped.is_some());
        // Loaded: its keys are the live cluster's again.
        self.capped_keys.lock().remove(&name);
        self.hooks.loaded(&cluster).await;
        *cluster.config.http_settings.write() = http_settings(&spec);
        let permits = spec.max_in_flight.max(1);
        let max_body = spec.max_body_bytes.unwrap_or(self.cfg.max_body_bytes);
        let bytes = ByteBudget::within(spec.max_in_flight_bytes.unwrap_or(max_body.saturating_mul(2)), Some(self.body_bytes.clone()));
        let rate = spec.max_requests_per_second.map(|r| Arc::new(RateLimiter::new(r, r.max(1.0))));
        let wake_time = started.elapsed();
        tracing::debug!(cluster = name, ms = wake_time.as_secs_f64() * 1e3, shards = recovery.shards, records = recovery.records, "cluster loaded");
        self.wakes.fetch_add(1, Ordering::Relaxed);
        // What the newcomer holds resident counts against requests at once (the reaper
        // recounts every cluster on its next round).
        self.request_memory.add_held_elsewhere(persist::resident_bytes(&cluster));
        let loaded = Arc::new(Loaded {
            cluster,
            data,
            meta,
            name: name.as_str().into(),
            spec: parking_lot::RwLock::new(Arc::new(spec)),
            last_used: AtomicU64::new(self.now_ms()),
            in_flight: AtomicUsize::new(0),
            streaming: AtomicUsize::new(0),
            unloaded: AtomicBool::new(false),
            leaving: AtomicBool::new(false),
            waiting: AtomicUsize::new(0),
            permits: Arc::new(Semaphore::new(permits)),
            permit_debt: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            rate: Mutex::new(rate),
            browser: Default::default(),
            browser_usage: Default::default(),
            bytes,
            requests: AtomicU64::new(0),
            metered: AtomicU64::new(0),
            cpu: search_index::cpu::Sink::default(),
            cpu_metered: AtomicU64::new(0),
            metrics: Default::default(),
            lease: held,
            kept_volatile: AtomicBool::new(false),
            default_max_body: self.cfg.max_body_bytes,
            wake_time,
            recovery,
        });
        Ok(loaded)
    }

    async fn load_inner(
        self: &Arc<Self>,
        spec: &ClusterSpec,
        data_store: Option<search_store::Store>,
        deadline: Option<Instant>,
        epoch: u64,
    ) -> anyhow::Result<(Arc<Cluster>, Arc<crate::meta_guard::CheckedMeta>, Option<Arc<ClusterData>>, persist::RecoveryStats)> {
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let received = data_store.as_ref().map_or(0, |ds| ds.received_bytes());
        let t = Instant::now();
        // Before anything it writes: a reset carried out by this load, and every commit point
        // after it, keep the cluster's own history.
        if let Some(ds) = &data_store {
            ds.set_history_window(&spec.name, spec.history.map(|d| d.as_millis() as u64));
        }
        if let Some(ds) = &data_store
            && epoch > 0
        {
            // Before reading anything: an older owner's later writes and acknowledgements then
            // find this claim and are refused (`persist`, ownership).
            match self.leases.get().is_some_and(|l| l.store_epochs()) {
                true => ds.claim_next(&spec.name).await.map(|_| ()),
                false => ds.claim_cluster(&spec.name).await,
            }
            .map_err(|e| e.context(format!("claiming cluster [{}] (lease epoch {epoch})", spec.name)))?;
        }
        let claim_ms = ms(t);
        let t = Instant::now();
        // Only states that load again are saved: a cluster must never be left unwakeable.
        let meta = Arc::new(crate::meta_guard::CheckedMeta::new(self.stores.meta_store(&spec.name).await?, spec.dialect));
        let store: Arc<dyn search_es::MetaStore> = meta.clone();
        let mut cfg = ClusterConfig::new(&spec.name);
        cfg.dialect = spec.dialect;
        cfg.node_name = self.cfg.node_name.clone();
        cfg.destructive_requires_name = spec.destructive_requires_name;
        cfg.node_settings = self.cfg.node_settings.clone();
        // Browser keys' `_msearch`/`_mget` items are charged where search-es parses them.
        cfg.item_charge = Some(Arc::new(Charger { node: Arc::downgrade(self), name: spec.name.clone() }));
        cfg.test_features = self.cfg.test_features;
        cfg.host_metrics = self.cfg.host_metrics;
        // Writes are work-conserving: a cluster's write pool runs all but one of the writes'
        // share of the node's slots, which `fair_write` grants round-robin across clusters, so a
        // cluster alone indexes on the node's idle CPU and several share it evenly. The last slot
        // is never one cluster's: a write holds its slot while it waits (on the cluster's own
        // inference endpoint, for one), and another tenant's write must still find one
        // (docs/search/architecture.md, "Thread pools on a shared node"). Every pool reports the
        // sizes of one processor.
        cfg.write_processors = self.fair_write.as_ref().map(|w| w.capacity().saturating_sub(1).max(1));
        cfg.sealer = self.cfg.sealer.clone();
        cfg.unsealed_secrets = self.cfg.unsealed_secrets;
        cfg.links = self.cfg.links.clone();
        // Only durable clusters follow or are followed.
        cfg.follow_grants = self.cfg.follow_grants.clone().filter(|_| data_store.is_some());
        cfg.sites = self.cfg.sites.clone();
        cfg.embedder = self.cfg.embedder.clone().map(|p| p as Arc<dyn search_es::xpack::inference::local::Embedder>);
        cfg.catalog_id = spec.catalog_id.clone();
        cfg.owner = spec.owner.clone();
        cfg.secret_refs = self.cfg.secret_refs.clone();
        cfg.streams = self.cfg.streams.clone();
        cfg.roll_postgres = self.cfg.roll_postgres.clone();
        cfg.branch_of = spec.branch_of.clone();
        cfg.parent = spec.parent.clone();
        cfg.lineage = spec.parent.as_deref().and_then(|p| self.cfg.lineages.as_ref().map(|l| l.of(p)));
        // Snapshot contents are durable only with object storage behind the cluster.
        cfg.default_repository = self.cfg.default_repository.clone().filter(|_| data_store.is_some());
        cfg.file_service_tokens = self.reads_file_service_tokens(&spec.name);
        cfg.audit = Some(search_es::xpack::security::audit::AuditLog(self.audit.clone()));
        cfg.request_memory = Some(self.request_memory.clone());
        cfg.cache_memory = Some(self.cache_memory.clone());
        cfg.reindex_node = Some(self.reindex.clone());
        cfg.connector_slots = Some(self.connector_slots.clone());
        let meta_ms = ms(t);
        let t = Instant::now();
        let mut cluster = Cluster::open(cfg, store).await?;
        let open_ms = ms(t);
        let t = Instant::now();
        *cluster.reindex_whitelist.write() = spec.reindex_whitelist.clone();
        cluster.node.id = stable_node_id(&spec.name);
        if cluster.state().version <= 1 {
            // A cluster that never wrote its state got a fresh `cluster_uuid`: keep it, so it
            // stays the same across wakes (clients and monitoring key on it). Once per cluster.
            cluster.update(|_| Ok(())).await.map_err(|e| anyhow::anyhow!("saving the new cluster's state: {}", e.reason()))?;
        }
        // Before any job can run: a branch's inherited jobs must not act as its parent's.
        Box::pin(search_es::branch::mark_inherited(&cluster)).await.map_err(|e| anyhow::anyhow!("marking what the branch inherited: {}", e.reason()))?;
        // Task results an earlier version kept in a `.tasks` that isn't hidden: hidden now.
        if let Err(e) = Box::pin(search_es::api::tasks::hide_results_index(&cluster)).await {
            tracing::warn!(cluster = spec.name, error = %e.reason(), "hiding the task results index failed");
        }
        // Secrets a node without a key kept in the clear are sealed now that this one has one.
        match Box::pin(search_es::seal::seal_leftovers(&cluster)).await {
            Ok(l) if l.changed == 0 => {}
            Ok(l) => {
                tracing::info!(cluster = spec.name, records = l.changed, "sealed the cluster's secrets stored in the clear or not bound to it");
                if !l.taken.is_empty() {
                    tracing::info!(cluster = spec.name, taken = ?l.taken, "took out of a branch the secrets it copied from its parent");
                }
            }
            Err(e) => tracing::warn!(cluster = spec.name, error = %e.reason(), "sealing secrets stored in the clear failed"),
        }
        // Keys that API keys made before such keys carried their makers' limits get them, or
        // (where their maker can't be told) stop working.
        match Box::pin(search_es::xpack::security::api_keys::settle_keys_made_by_keys(&cluster)).await {
            Ok(settled) => {
                for key_id in &settled.rebuilt {
                    tracing::info!(cluster = spec.name, key_id, "gave an API key that an API key made its maker's limits");
                }
                for key_id in &settled.invalidated {
                    tracing::info!(cluster = spec.name, key_id, "invalidated an API key that an API key made: which key made it, and so what limits it, can't be told");
                }
            }
            Err(e) => tracing::warn!(cluster = spec.name, error = %e.reason(), "settling the API keys that API keys made failed"),
        }
        // Once per cluster: the keys an earlier settlement left with no limit are settled
        // again, by the rule that asks no clock which key came first.
        match Box::pin(search_es::xpack::security::api_keys::resettle_keys_made_by_keys(&cluster)).await {
            Ok(settled) => {
                for key_id in &settled.rebuilt {
                    tracing::info!(cluster = spec.name, key_id, "gave an API key that an API key made its maker's limits: it was settled with none before");
                }
                for key_id in &settled.invalidated {
                    tracing::info!(cluster = spec.name, key_id, "invalidated an API key that an API key made: it was settled with no limit before, a key of its person's has limits, and which key made it can't be told");
                }
            }
            Err(e) => tracing::warn!(cluster = spec.name, error = %e.reason(), "settling again the API keys that API keys made failed"),
        }
        // Once per cluster: the fields a writer under a document restriction may have typed
        // while #2838's keyword exception was live are marked, and a restriction that names one
        // reads nothing until its operator puts the field's mapping again (docs/search/dls-invariant.md).
        match Box::pin(search_es::xpack::security::invariant::seed_typed_by_restricted(&cluster)).await {
            Ok(marked) => {
                for (index_uuid, field) in &marked {
                    tracing::info!(cluster = spec.name, index_uuid, field, "a document restriction that names this field reads nothing until the field's mapping is put again: a writer under a restriction may have given it its type");
                }
            }
            Err(e) => tracing::warn!(cluster = spec.name, error = %e.reason(), "marking the fields a restricted writer may have typed failed"),
        }
        Box::pin(search_es::xpack::entsearch::sync::adopt_existing(&cluster)).await.map_err(|e| anyhow::anyhow!("pausing the connectors from before roll ran syncs: {}", e.reason()))?;
        let fixups_ms = ms(t);
        let t = Instant::now();
        let mut stats = persist::RecoveryStats::default();
        let data = match data_store {
            Some(ds) => {
                let verify_owner = epoch > 0 && ds.wal().config().sync_objects;
                let data = ClusterData::new(ds, &spec.name, self.tasks.clone());
                data.set_lease_deadline(deadline);
                data.set_lease_check(self.leases.get().and_then(|l| l.validity(&spec.name)));
                data.set_verify_owner(verify_owner);
                data.set_analysis_budget(self.analysis.clone());
                // A cluster with no tenant (the operator's) is a tenant of its own; one with no
                // payer counts toward its tenant.
                let tenant = spec.owner.clone().unwrap_or_else(|| format!("cluster:{}", spec.name));
                data.set_merge_budget(self.merges.clone(), spec.payer.clone().unwrap_or_else(|| tenant.clone()), tenant);
                data.set_follow_config(self.cfg.follow);
                cluster.engine = search_es::engine::Engine::with_storage(data.clone());
                stats = data.recover(&cluster).await?;
                // A leader's grants are evaluated again against the security state it loaded
                // (whatever changed it while nobody watched), and a cluster that still has
                // followers says what this tenure adopted before it serves anything.
                Box::pin(search_es::xpack::ccr::reevaluate_grants(&cluster)).await.map_err(|e| anyhow::anyhow!("evaluating the cluster's replication grants: {}", e.reason()))?;
                let followed = cluster.config.follow_grants.as_ref().is_some_and(|g| !g.held(search_es::remote::links::local_ref(&cluster)).is_empty());
                if followed {
                    use search_es::xpack::ccr::FollowStorage;
                    Box::pin(data.make_followable(&cluster)).await.map_err(|e| anyhow::anyhow!("saying what this tenure adopted: {}", e.reason()))?;
                }
                // Async results an earlier instance stored; their changes are stored from now on.
                if let Err(e) = cluster.restore_async_results() {
                    tracing::warn!(cluster = spec.name, error = %e.reason(), "reading stored async results failed");
                }
                // Deployments it had running start again, as after an Elasticsearch restart.
                cluster.restore_ml_deployments();
                Some(data)
            }
            None => None,
        };
        let cluster = Arc::new(cluster);
        // At its spend cap it takes no billable work, its own scheduled jobs included: whoever
        // loads it (roll's reseal after a key rotation, the control plane's reads), its scheduler
        // is held until the cap lifts (`Node::apply_spec`).
        cluster.jobs.hold(&cluster, spec.spend_capped.is_some());
        // `wait_for_completion=false` by-query tasks run on after their response.
        cluster.enable_background_tasks();
        if let Some(d) = &data {
            // Follower indices keep reading their leaders.
            d.bind(&cluster);
            d.ensure_follow_task(&cluster);
        }
        if data.is_some() {
            // Snapshot copies a crash left unrecorded; off the wake path (it lists the pins).
            let (c, grace) = (Arc::downgrade(&cluster), self.cfg.snapshot_leftover_grace);
            tokio::spawn(async move {
                let Some(c) = c.upgrade() else { return };
                if let Err(e) = search_es::api::snapshots::sweep_leftover_copies(&c, grace).await {
                    tracing::debug!(cluster = c.name, error = %e.reason(), "sweeping leftover snapshot copies failed");
                }
            });
        }
        // Where a wake's time goes (docs/benchmarks/search.md, "Cold start").
        tracing::debug!(
            cluster = spec.name,
            claim_ms,
            meta_ms,
            open_ms,
            fixups_ms,
            manifests_ms = stats.manifests.as_secs_f64() * 1e3,
            segments_ms = stats.segments_time.as_secs_f64() * 1e3,
            replay_ms = stats.replay.as_secs_f64() * 1e3,
            data_ms = ms(t),
            segments = stats.segments,
            fetching = stats.fetching,
            received_mb = self.stores.data().map_or(0, |ds| ds.received_bytes().saturating_sub(received)) as f64 / 1e6,
            "cluster load phases"
        );
        Ok((cluster, meta, data, stats))
    }

    /// Clusters idle (no request in flight, none for `older_than`, nothing pinning them).
    ///
    /// A pinned cluster counts as used while pinned, so its idle time starts when the pin ends
    /// (checked every reaper tick): a task that ran past the idle timeout keeps its stored result
    /// for a whole timeout afterwards, for the client that polls `_tasks/<id>`.
    ///
    /// A cluster's own [`ClusterSpec::idle_unload`] overrides `older_than`. Clusters holding
    /// documents only in memory are left out (see [`NodeConfig::unload_memory_only`]).
    pub fn idle(&self, older_than: Duration) -> Vec<String> {
        self.idle_with(Some(older_than))
    }

    /// [`Node::idle`] with the node's default timeout optional: clusters without a timeout of
    /// their own never idle when it is `None`.
    fn idle_with(&self, default: Option<Duration>) -> Vec<String> {
        let now = self.now_ms();
        let map = self.clusters.read();
        map.iter()
            .filter_map(|(k, s)| s.get().map(|l| (k, l)))
            .filter(|(_, l)| {
                // First, so expired contexts are dropped on every tick.
                if l.held_by_contexts(now, self.cfg.context_pin) {
                    return false;
                }
                let limit = l.spec().idle_unload.or(default);
                let idle_past = |l: &Loaded| limit.is_some_and(|t| l.in_flight() == 0 && now.saturating_sub(l.last_used.load(Ordering::SeqCst)) >= t.as_millis() as u64);
                if l.pinned() {
                    if l.in_use_by_work() {
                        l.last_used.fetch_max(now, Ordering::SeqCst);
                    } else if idle_past(l) {
                        // Only stream syncs hold it, and nobody uses it: they stop after their
                        // page, and a later tick lets it go.
                        l.cluster.xpack.connector_syncs.yield_streams();
                    }
                    return false;
                }
                idle_past(l) && self.may_drop(l, "idle")
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Whether an automatic unload may drop `l`: its documents are durable, it holds none, or
    /// the node accepts losing them ([`NodeConfig::unload_memory_only`]).
    fn may_drop(&self, l: &Loaded, why: &str) -> bool {
        if l.data.is_some() || self.cfg.unload_memory_only {
            return true;
        }
        let holds_docs = l.cluster.engine.indices_snapshot().iter().any(|ie| ie.shards.iter().any(|se| se.shard.max_seq_no() >= 0));
        if holds_docs && !l.kept_volatile.swap(true, Ordering::Relaxed) {
            tracing::warn!(cluster = &*l.name, reason = why, "not unloading a cluster whose documents live only in memory (the store provider has no data store)");
        }
        !holds_docs
    }

    /// Unloads instance `l` (not a load of its cluster since) if nothing has used it: no request
    /// since it loaded or in flight, and no work keeping it (a task, a job, a sync, a run). For a
    /// load roll made for its own work, which must never end anyone's. Whether it unloaded.
    pub async fn unload_if_unused(&self, l: &Arc<Loaded>) -> bool {
        for _ in 0..20 {
            if l.requests() > 0 || l.in_flight() > 0 || l.pinned() {
                return false;
            }
            if self.unload_inner(&l.name, true, Some(l), search_es::tasks::USER_CANCEL_REASON, true).await {
                return true;
            }
            // Unloaded or loaded again meanwhile: nothing of this instance's to do.
            if !self.get_loaded(&l.name).is_some_and(|x| Arc::ptr_eq(&x, l)) {
                return false;
            }
            // Held for a moment (the load's reconcile, a metering pass): again shortly. An opener
            // still holding it counts a request once it's in.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// Whether a cluster that holds `resident` bytes loaded (what its shards held when it was last
    /// measured, as [`persist::resident_bytes`] counts; at least what any wake needs) can wake now
    /// without unloading another to stay within the node's memory budget: always without a
    /// budget, and when no cluster is loaded (there's none to take room from). Roll's own wakes
    /// wait for room rather than take it from a cluster in use.
    pub fn wake_fits(&self, resident: u64) -> bool {
        let Some(budget) = self.cfg.memory_budget else { return true };
        if !self.clusters.read().values().any(|s| s.get().is_some()) {
            return true;
        }
        self.held_bytes().saturating_add(resident.max(WAKE_ROOM)) <= budget
    }

    /// What is counted against the node's memory budget now: what loaded clusters hold, their merges, requests and caches, and the embedder.
    pub fn held_bytes(&self) -> u64 {
        let loaded: Vec<Arc<Loaded>> = self.clusters.read().values().filter_map(|s| s.get().cloned()).collect();
        let held: u64 = loaded.iter().map(|l| persist::resident_bytes(&l.cluster) + persist::merge_bytes(&l.cluster)).sum::<u64>() + self.cfg.embedder.as_ref().map_or(0, |e| e.resident_bytes());
        held.saturating_add(self.request_memory.used()).saturating_add(self.cache_memory.used())
    }

    /// Unloads a cluster unless requests are in flight: commits its shards, detaches them from
    /// the WAL, releases its lease and memory. Returns whether it was unloaded.
    pub async fn unload(&self, name: &str) -> bool {
        self.unload_with(name, true, None).await
    }

    /// [`Node::unload`] of instance `l` only: a load of its cluster since is left alone.
    pub async fn unload_instance(&self, l: &Arc<Loaded>) -> bool {
        self.unload_with(&l.name, true, Some(l)).await
    }

    /// [`Node::unload`] because the cluster's lease is moving to another node (a drain, a
    /// rebalance): the tasks it stops report [`HANDED_OVER`] as why. It waits for requests, not for
    /// answers that are only being sent ([`Lease::hold`]): nobody else gets at the cluster meanwhile.
    pub async fn hand_over(&self, name: &str) -> bool {
        self.unload_for(name, true, None, HANDED_OVER).await
    }

    /// Tells what runs on cluster `name`, which moves to another node, to end: its tasks, requests that somebody waits for among them, are
    /// cancelled, saying so, and those that wait for their turn don't begin. A write that has only to be stored isn't one that can be
    /// told. To be said again until the cluster is unloaded: one that was just about to begin isn't a task yet.
    pub fn end_requests(&self, name: &str) {
        let Some(l) = self.get_loaded(name) else { return };
        let first = !l.leaving.swap(true, Ordering::SeqCst);
        let ended = search_es::api::tasks::cancel_all(&l.cluster, HANDED_OVER);
        if first {
            tracing::info!(cluster = name, tasks = ended.len(), "ending what runs on a cluster that moves");
        }
    }

    /// [`Node::hand_over`] at once, whatever still runs ([`Node::force_unload`]): what isn't
    /// acknowledged by now won't be.
    pub async fn hand_over_now(&self, name: &str) -> bool {
        self.unload_for(name, false, None, HANDED_OVER).await
    }

    /// Unloads `name`; with `only`, just that instance (a reload since is left alone).
    async fn unload_with(&self, name: &str, flush: bool, only: Option<&Arc<Loaded>>) -> bool {
        self.unload_for(name, flush, only, search_es::tasks::USER_CANCEL_REASON).await
    }

    /// [`Node::unload_with`], the running tasks reporting `why` they were cancelled.
    async fn unload_for(&self, name: &str, flush: bool, only: Option<&Arc<Loaded>>, why: &str) -> bool {
        self.unload_inner(name, flush, only, why, false).await
    }

    /// [`Node::unload_for`]; `unused`: only if nothing has used the instance, checked again once it's
    /// closed (a request since it loaded, work keeping it, or an opener still holding it).
    async fn unload_inner(&self, name: &str, flush: bool, only: Option<&Arc<Loaded>>, why: &str, unused: bool) -> bool {
        let _t = self.transition(name).await;
        let loaded = {
            let mut map = self.clusters.write();
            let Some(l) = map.get(name).and_then(|s| s.get().cloned()) else { return false };
            if only.is_some_and(|o| !Arc::ptr_eq(o, &l)) {
                return false;
            }
            // Pairs with `enter`, which counts itself in flight before checking `closed`: mark
            // closed, then check in-flight (see the module docs).
            l.closed.store(true, Ordering::SeqCst);
            let busy = if why == HANDED_OVER { l.in_flight.load(Ordering::SeqCst) } else { l.in_flight() };
            if flush && busy > 0 {
                l.closed.store(false, Ordering::SeqCst);
                return false;
            }
            // Held by the map's slot, this function and the caller's `only`: anyone else (an
            // opener that hasn't pinned yet) uses it.
            if unused && (l.requests() > 0 || l.pinned() || Arc::strong_count(&l) > 3) {
                l.closed.store(false, Ordering::SeqCst);
                return false;
            }
            map.remove(name);
            l
        };
        // Tasks still running (the cluster was unloaded on purpose: deleted, handed over, put to
        // sleep) would vanish with it: they end now as cancelled, which `_tasks` reports.
        let cancelled = search_es::api::tasks::cancel_all(&loaded.cluster, why);
        // Watch and monitor runs end too: none keeps sending, or holds the cluster, once it's gone.
        let ended = search_es::xpack::abort_runs(&loaded.cluster).await;
        if ended > 0 {
            tracing::info!(cluster = name, runs = ended, "ended the watch and monitor runs of a cluster being unloaded");
        }
        // (By force they've been told already, and had their time.)
        if !cancelled.is_empty() && (flush || !loaded.leaving.load(Ordering::SeqCst)) {
            // They stop between documents; a few seconds at most, so a stuck one can't hold the
            // unload (its writes find the cluster closed below).
            let ended = search_es::api::tasks::wait_for(&loaded.cluster, &cancelled, std::time::Duration::from_secs(5)).await;
            tracing::info!(cluster = name, tasks = cancelled.len(), ended, "cancelled the running tasks of a cluster being unloaded");
        }
        // Connector syncs stop as `suspended`, for the next load to resume (before the hook
        // below, which records when the cluster is due next: at once, for such a job). A forced
        // unload writes nothing: its syncs only stop, and the next owner finds their jobs stale.
        if flush {
            search_es::xpack::entsearch::sync::suspend(&loaded.cluster).await;
        } else {
            search_es::xpack::entsearch::sync::close(&loaded.cluster);
        }
        self.hooks.unloading(&loaded.cluster).await;
        // Failed logins the node refuses while it sleeps are recorded as it last asked.
        self.audit.remember(name, loaded.spec().catalog_id.as_deref(), search_es::xpack::security::audit::snapshot(&loaded.cluster));
        // At its spend cap, its own keys are still told why it refuses them while it sleeps here
        // (not when it's handed to another node, which keeps its own).
        let spec = loaded.spec();
        match (spec.spend_capped.is_some() && why != HANDED_OVER).then(|| search_es::xpack::security::api_keys::KeyRecords::of(&loaded.cluster)).flatten() {
            Some(k) => self.capped_keys.lock().insert(name.to_string(), (spec.catalog_id.clone(), k)),
            None => self.capped_keys.lock().remove(name),
        };
        if flush
            && loaded.data.is_some()
            && let Err(e) = loaded.cluster.sync_async_results().await
        {
            tracing::warn!(cluster = name, error = %e.reason(), "storing async results on unload failed");
        }
        if flush
            && loaded.data.is_some()
            && let Err(e) = loaded.cluster.sync_ml_deployments(true).await
        {
            tracing::warn!(cluster = name, error = %e.reason(), "storing deployment assignments on unload failed");
        }
        // Requests still running on this instance (a forced unload) can't change it any more.
        loaded.meta.close();
        if !flush
            && loaded.lease.is_some()
            && let Some(d) = &loaded.data
        {
            // Nor acknowledge anything: once the lease is released below, the next owner may
            // replay the WAL before a write still in flight here is durable.
            d.revoke_lease();
        }
        if let Some(d) = &loaded.data {
            let flush = flush && d.failed().is_none();
            if let Err(e) = d.close(&loaded.cluster, flush).await {
                // Everything acknowledged is in the WAL (and stays replayable): only the commit
                // that would have made the next wake faster failed.
                tracing::warn!(cluster = name, error = %e, "flushing on unload failed");
            }
        }
        if let (Some(leases), Some(h)) = (self.leases.get(), loaded.lease)
            && let Err(e) = leases.release(name, self.node_id(), h.epoch).await
        {
            tracing::warn!(cluster = name, error = %e, "releasing the cluster's lease failed");
        }
        self.stores.release(name).await;
        // Streams ended before their lease came back, so they've counted theirs; those that go on after this see to theirs themselves
        // (`Streaming::finish`).
        loaded.unloaded.store(true, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        self.carry_over(&loaded);
        drop(loaded);
        self.unloads.fetch_add(1, Ordering::Relaxed);
        self.residency.notify_waiters();
        release_memory();
        tracing::debug!(cluster = name, flush, "cluster unloaded");
        true
    }

    /// What an unloaded instance counted and nobody took yet, kept for the next metering pass.
    fn carry_over(&self, loaded: &Loaded) {
        let left = loaded.unmetered();
        if left > 0 {
            *self.unmetered.lock().entry(loaded.id().to_string()).or_default() += left;
        }
        let cpu = loaded.unmetered_cpu();
        if cpu > 0 {
            let mut m = self.unmetered_cpu.lock();
            let e = m.entry(loaded.id().to_string()).or_default();
            *e = e.saturating_add(cpu);
        }
        let (i, o) = loaded.cluster.xpack.tokens.take();
        if i > 0 || o > 0 {
            let mut t = self.unmetered_tokens.lock();
            let e = t.entry(loaded.id().to_string()).or_default();
            *e = (e.0.saturating_add(i), e.1.saturating_add(o));
        }
        let seen = Observed::take_from(loaded);
        if !seen.is_empty() {
            self.unobserved.lock().entry(loaded.id().to_string()).or_default().extend(seen);
        }
    }

    /// Drops a cluster at once, without writing (it lost its lease, or its storage failed):
    /// requests in flight finish on the old instance, whose writes can no longer be
    /// acknowledged.
    pub async fn force_unload(&self, name: &str) -> bool {
        self.unload_with(name, false, None).await
    }

    fn spawn_force_unload(self: &Arc<Self>, loaded: &Arc<Loaded>) {
        let me = self.clone();
        let loaded = loaded.clone();
        let guard = TaskGuard::new(&self.tasks);
        tokio::spawn(async move {
            let _g = guard;
            me.unload_with(&loaded.name.clone(), false, Some(&loaded)).await;
        });
    }

    /// Replaces a loaded cluster's description (new credentials, limits), at once: the request
    /// rate, the concurrency cap (permits are added, or retired as they come back) and the
    /// byte budget included. A cluster being woken gets it as soon as its load finishes (its
    /// catalog read may predate the change); unloaded clusters read the catalog when they wake.
    /// What the engine fixed at load (dialect, `destructive_requires_name`) needs a reload.
    pub fn update_spec(&self, spec: ClusterSpec) {
        if let Some(ds) = self.stores.data() {
            ds.set_history_window(&spec.name, spec.history.map(|d| d.as_millis() as u64));
        }
        let loaded = {
            let map = self.clusters.read();
            match map.get(&spec.name) {
                Some(slot) => match slot.get() {
                    Some(l) => l.clone(),
                    None => {
                        // Loading: `open` applies it right after the instance is published.
                        self.pending_specs.lock().insert(spec.name.clone(), spec);
                        return;
                    }
                },
                None => return,
            }
        };
        // A pending update is older than this one (it saw the slot loading): drop it so the
        // publishing opener can't apply it after this.
        let mut pending = self.pending_specs.lock();
        pending.remove(&spec.name);
        let wants_reaper = spec.idle_unload.is_some() || spec.max_resident_bytes.is_some();
        let replan = wants_reaper || loaded.spec().idle_unload.is_some();
        Self::apply_spec(&loaded, spec);
        drop(pending);
        if wants_reaper {
            // The next request starts a reaper if none runs.
            self.reaper_wanted.store(true, Ordering::SeqCst);
        }
        if replan {
            self.reaper_kick.notify_waiters();
        }
    }

    fn apply_spec(l: &Loaded, spec: ClusterSpec) {
        let cur = l.spec();
        if cur.reindex_whitelist != spec.reindex_whitelist {
            *l.cluster.reindex_whitelist.write() = spec.reindex_whitelist.clone();
        }
        if cur.max_requests_per_second != spec.max_requests_per_second {
            *l.rate.lock() = spec.max_requests_per_second.map(|r| Arc::new(RateLimiter::new(r, r.max(1.0))));
        }
        let (old, new) = (cur.max_in_flight.max(1), spec.max_in_flight.max(1));
        if new > old {
            // Cancel retirements still owed first, then add the rest.
            let mut add = new - old;
            while add > 0 {
                let d = l.permit_debt.load(Ordering::SeqCst);
                if d == 0 {
                    break;
                }
                let take = d.min(add);
                if l.permit_debt.compare_exchange(d, d - take, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                    add -= take;
                }
            }
            l.permits.add_permits(add);
        } else if new < old {
            let gone = l.permits.forget_permits(old - new);
            l.permit_debt.fetch_add(old - new - gone, Ordering::SeqCst);
        }
        let max_body = spec.max_body_bytes.unwrap_or(l.default_max_body);
        l.bytes.set_limit(spec.max_in_flight_bytes.unwrap_or(max_body.saturating_mul(2)));
        *l.cluster.config.http_settings.write() = http_settings(&spec);
        // At its spend cap its scheduler starts nothing; the cap lifted, it runs what came due.
        l.cluster.jobs.hold(&l.cluster, spec.spend_capped.is_some());
        *l.spec.write() = Arc::new(spec);
    }

    /// Applies an update that raced the cluster's load (see [`Node::update_spec`]).
    fn apply_pending_spec(&self, l: &Loaded) {
        let _map = self.clusters.write();
        // Applied under the pending lock, like direct updates: they apply in the order made.
        let mut pending = self.pending_specs.lock();
        if let Some(spec) = pending.remove(&*l.name) {
            Self::apply_spec(l, spec);
        }
    }

    /// Makes `child` a branch of `parent` (now).
    pub async fn branch(&self, parent: &str, child: &str) -> anyhow::Result<()> {
        self.branch_at(parent, child, None).await
    }

    /// Makes `child` a branch of `parent` as of `at_ms` (`None`: now). A loaded parent is
    /// committed first, so the child sees everything acknowledged; segments are shared, not
    /// copied.
    pub async fn branch_at(&self, parent: &str, child: &str, at_ms: Option<u64>) -> anyhow::Result<()> {
        anyhow::ensure!(self.get_loaded(child).is_none(), "cluster [{child}] is loaded");
        if let Some(l) = self.get_loaded(parent)
            && let Some(d) = &l.data
        {
            d.flush_all(&l.cluster, false).await?;
        }
        self.stores.branch_at(parent, child, at_ms).await
    }

    /// Deletes a cluster's data (unloading it first, without flushing).
    pub async fn delete_cluster(&self, name: &str) -> anyhow::Result<()> {
        self.force_unload(name).await;
        self.capped_keys.lock().remove(name);
        self.audit.forget(name).await;
        self.stores.delete(name).await
    }

    /// Flushes every shard of a loaded cluster to object storage.
    pub async fn flush(&self, name: &str) -> anyhow::Result<()> {
        if let Some(l) = self.get_loaded(name)
            && let Some(d) = &l.data
        {
            d.flush_all(&l.cluster, false).await?;
        }
        Ok(())
    }

    /// Docs, bytes and loaded memory of a cluster (from the engine when loaded, else from its
    /// commit points).
    pub async fn usage(&self, name: &str) -> anyhow::Result<Usage> {
        if let Some(l) = self.get_loaded(name) {
            let mut u = Usage { loaded: true, requests: l.requests(), ..Usage::default() };
            for ie in l.cluster.engine.indices_snapshot() {
                for se in &ie.shards {
                    let s = se.shard.stats();
                    u.docs += s.num_docs;
                    u.deleted_docs += s.deleted_docs;
                    u.store_bytes += s.segment_bytes;
                }
            }
            u.resident_bytes = persist::resident_bytes(&l.cluster);
            return Ok(u);
        }
        match self.stores.data() {
            Some(store) => {
                let cu = store.cluster_usage(name).await?;
                Ok(Usage { loaded: false, docs: cu.docs, deleted_docs: cu.deleted_docs, store_bytes: cu.segment_bytes, ..Usage::default() })
            }
            None => Ok(Usage::default()),
        }
    }

    /// Requests served per cluster since the previous call (metering): loaded clusters and
    /// those unloaded meanwhile, each request counted once. Only requests admitted to their
    /// cluster count (not ones refused by authentication or limits). Keyed by [`Loaded::id`].
    pub fn take_request_counts(&self) -> Vec<(String, u64)> {
        let loaded: Vec<Arc<Loaded>> = self.clusters.read().values().filter_map(|s| s.get().cloned()).collect();
        let mut out: HashMap<String, u64> = std::mem::take(&mut *self.unmetered.lock());
        for l in loaded {
            let n = l.unmetered();
            if n > 0 {
                *out.entry(l.id().to_string()).or_default() += n;
            }
        }
        let mut v: Vec<(String, u64)> = out.into_iter().collect();
        v.sort_unstable();
        v
    }

    /// The CPU time each cluster's requests took on this node since the previous call (metered
    /// as request CPU): every thread a request ran on, from admission to its answer being
    /// durable (`search_index::cpu`); loaded clusters and those unloaded meanwhile, each
    /// nanosecond reported once. Keyed by [`Loaded::id`].
    pub fn take_request_cpu(&self) -> Vec<(String, Duration)> {
        let loaded: Vec<Arc<Loaded>> = self.clusters.read().values().filter_map(|s| s.get().cloned()).collect();
        let mut out: HashMap<String, u64> = std::mem::take(&mut *self.unmetered_cpu.lock());
        for l in loaded {
            let n = l.unmetered_cpu();
            if n > 0 {
                let e = out.entry(l.id().to_string()).or_default();
                *e = e.saturating_add(n);
            }
        }
        let mut v: Vec<(String, Duration)> = out.into_iter().map(|(k, n)| (k, Duration::from_nanos(n))).collect();
        v.sort_unstable();
        v
    }

    /// Provider tokens of completions and chat answers per cluster since the previous call, as
    /// `(input, output)` (metered, not priced: the provider bills them;
    /// `search_es::xpack::inference::tokens`): loaded clusters and those unloaded meanwhile.
    /// Keyed by [`Loaded::id`].
    pub fn take_tokens(&self) -> Vec<(String, (u64, u64))> {
        let loaded: Vec<Arc<Loaded>> = self.clusters.read().values().filter_map(|s| s.get().cloned()).collect();
        let mut out: HashMap<String, (u64, u64)> = std::mem::take(&mut *self.unmetered_tokens.lock());
        for l in loaded {
            let (i, o) = l.cluster.xpack.tokens.take();
            if i > 0 || o > 0 {
                let e = out.entry(l.id().to_string()).or_default();
                *e = (e.0.saturating_add(i), e.1.saturating_add(o));
            }
        }
        let mut v: Vec<(String, (u64, u64))> = out.into_iter().collect();
        v.sort_unstable();
        v
    }

    /// The CPU time each cluster's inputs took on the embedding pool since the previous call,
    /// keyed by [`Loaded::id`] like the other observations (metered as inference).
    pub fn take_inference_cpu(&self) -> Vec<(String, Duration)> {
        self.cfg.embedder.as_ref().map(|e| e.take_cpu()).unwrap_or_default()
    }

    /// Every cluster's request metrics and slow log entries since the previous call (loaded
    /// clusters and those unloaded meanwhile), each handed on once. Keyed by [`Loaded::id`].
    pub fn take_observations(&self) -> Vec<(String, Observed)> {
        let loaded: Vec<Arc<Loaded>> = self.clusters.read().values().filter_map(|s| s.get().cloned()).collect();
        let mut out: HashMap<String, Observed> = std::mem::take(&mut *self.unobserved.lock());
        for l in loaded {
            let seen = Observed::take_from(&l);
            if !seen.is_empty() {
                out.entry(l.id().to_string()).or_default().extend(seen);
            }
        }
        let mut v: Vec<(String, Observed)> = out.into_iter().collect();
        v.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// What [`Node::take_observations`] would hand on for the cluster `name` with id `id`
    /// ([`Loaded::id`]), left in place (an API read between two metering passes). An instance
    /// loaded under `name` with another id is another cluster, and isn't read.
    pub fn peek_observations(&self, name: &str, id: &str) -> Observed {
        let mut out = Observed::default();
        if let Some(o) = self.unobserved.lock().get(id) {
            out.minutes.extend(o.minutes.iter().cloned());
            out.slow.extend(o.slow.iter().cloned());
            out.analytics.cleared = o.analytics.cleared.clone();
            out.analytics.enabled = o.analytics.enabled.clone();
            out.analytics.hours = o.analytics.hours.clone();
            out.analytics.experiments = o.analytics.experiments.clone();
            out.browser.extend(o.browser.iter().cloned());
        }
        if let Some(l) = self.get_loaded(name).filter(|l| l.id() == id) {
            let analytics = search_es::analytics::Taken { hours: l.cluster.analytics.peek(), experiments: l.cluster.analytics.peek_experiments(), ..Default::default() };
            out.extend(Observed { minutes: l.metrics.peek(), slow: l.cluster.engine.slowlog.peek(), analytics, browser: l.browser_usage.peek() });
            // Loaded here: which indices have analytics on now decides what reads may show.
            out.analytics.enabled = Some(l.cluster.analytics.enabled_names());
        }
        out
    }

    /// Request body bytes in flight across clusters (`NodeConfig::max_in_flight_bytes`): what a
    /// front end that buffers a body before handing it on (roll's control plane) charges while
    /// it reads.
    pub fn body_budget(&self) -> &Arc<ByteBudget> {
        &self.body_bytes
    }

    /// Drops what an unloaded cluster with id `id` ([`Loaded::id`]) left for the next metering
    /// pass: its requests and observations (it was deleted, so nothing may bill or show them).
    pub fn forget_cluster(&self, id: &str) {
        self.unmetered.lock().remove(id);
        self.unmetered_tokens.lock().remove(id);
        self.unmetered_cpu.lock().remove(id);
        self.unobserved.lock().remove(id);
        self.capped_keys.lock().retain(|_, (cid, _)| cid.as_deref() != Some(id));
    }

    /// How many capped clusters' keys this node keeps (`capped_keys`): tests.
    pub fn capped_keys_held(&self) -> usize {
        self.capped_keys.lock().len()
    }

    /// Applies memory budgets: commits clusters over their own `max_resident_bytes` (moving
    /// buffers and in-heap segments to files), then, while the node holds more than its
    /// `memory_budget` minus `room` (memory a wake is about to need), unloads the least recently
    /// used clusters with no request in flight. Returns the clusters unloaded.
    pub async fn enforce_memory(&self, room: u64) -> Vec<String> {
        self.enforce_memory_with(room, true).await
    }

    async fn enforce_memory_with(&self, room: u64, commit: bool) -> Vec<String> {
        let loaded: Vec<Arc<Loaded>> = self.clusters.read().values().filter_map(|s| s.get().cloned()).collect();
        if loaded.is_empty() {
            self.request_memory.set_held_elsewhere(self.cfg.embedder.as_ref().map_or(0, |e| e.resident_bytes()));
            return Vec::new();
        }
        // Kept async results past their keep-alive go (and give their memory back) even on a
        // cluster nobody calls.
        let now = search_es::time::now_millis();
        for l in &loaded {
            l.cluster.xpack.results.sweep(now);
        }
        let mut sizes: Vec<(Arc<Loaded>, u64)> = loaded.into_iter().map(|l| {
            let r = persist::resident_bytes(&l.cluster);
            (l, r)
        }).collect();
        for (l, r) in sizes.iter_mut().filter(|_| commit) {
            if let (Some(max), Some(d)) = (l.spec().max_resident_bytes, &l.data)
                && *r > max
            {
                match d.flush_all(&l.cluster, false).await {
                    Ok(()) => *r = persist::resident_bytes(&l.cluster),
                    Err(e) => tracing::warn!(cluster = &*l.name, error = %e, "committing a cluster over its memory budget failed"),
                }
            }
        }
        // Their running merges' memory counts too, and an unload gives it back (it stops them).
        for (l, r) in sizes.iter_mut() {
            *r += persist::merge_bytes(&l.cluster);
        }
        let mut evicted = Vec::new();
        // One budget: what the clusters and the node's embedding model (its batches included)
        // hold resident leaves the rest to requests.
        let mut total: u64 = sizes.iter().map(|(_, r)| *r).sum::<u64>() + self.cfg.embedder.as_ref().map_or(0, |e| e.resident_bytes());
        self.request_memory.set_held_elsewhere(total);
        let Some(budget) = self.cfg.memory_budget else { return evicted };
        // Residents and requests share the budget, and requests can't be evicted: idle clusters
        // make room for both.
        // Caches hold at most their own budget, outside requests' (taken out of it).
        let over = |total: u64| total.saturating_add(self.request_memory.used()).saturating_add(self.cache_memory.used()).saturating_add(room) > budget;
        if !over(total) {
            return evicted;
        }
        // Clusters holding scrolls or points in time go last.
        sizes.sort_by_key(|(l, _)| (l.pinned() || l.cluster.contexts.latest_expiry().is_some(), l.last_used.load(Ordering::SeqCst)));
        for (l, r) in sizes {
            if !over(total) {
                break;
            }
            // A running task (a reindex from remote, a by-query run in the background) would be
            // lost with the cluster: it stays. So does a running connector sync: unloaded, it's
            // suspended, and its job is due at once, which would load the cluster straight back.
            if l.in_flight() > 0 || !l.cluster.tasks.is_empty() || l.cluster.xpack.connector_syncs.busy() || !self.may_drop(&l, "memory budget") {
                continue;
            }
            if self.unload_with(&l.name, true, Some(&l)).await {
                tracing::info!(cluster = &*l.name, resident = r, total, budget, "unloaded a cluster to stay within the node's memory budget");
                total = total.saturating_sub(r);
                self.request_memory.set_held_elsewhere(total);
                evicted.push(l.name.to_string());
            }
        }
        evicted
    }

    /// Unloads every cluster (flushing, handing leases back) and closes the WAL; new loads are
    /// refused from now on. For SIGTERM: deploys and Spot reclaims.
    pub async fn shutdown(&self, timeout: Duration) -> anyhow::Result<()> {
        self.shutting_down.store(true, Ordering::SeqCst);
        // Searches and background tasks stop at their next cancellation check instead of
        // holding the unload until the deadline.
        self.cancel_tasks();
        let deadline = Instant::now() + timeout;
        loop {
            let names = self.loaded();
            if names.is_empty() {
                break;
            }
            for n in names {
                if !self.unload(&n).await && Instant::now() >= deadline {
                    // Requests still running: their writes are in the WAL; don't wait forever.
                    self.force_unload(&n).await;
                }
            }
            if !self.loaded().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        self.audit.flush_all().await;
        if let Some(store) = self.stores.data() {
            store.close().await?;
        }
        Ok(())
    }

    /// What the reaper has to watch this round: whether memory budgets apply (a node budget,
    /// or a loaded cluster with its own), and the shortest idle timeout of a loaded cluster.
    fn reaper_plan(&self) -> (bool, Option<Duration>) {
        let mut budgets = self.cfg.memory_budget.is_some();
        let mut idle = None::<Duration>;
        for l in self.clusters.read().values().filter_map(|s| s.get()) {
            let spec = l.spec();
            budgets |= spec.max_resident_bytes.is_some();
            if let Some(t) = spec.idle_unload.or(self.cfg.idle_unload) {
                idle = Some(idle.map_or(t, |i| i.min(t)));
            }
        }
        (budgets, idle)
    }

    fn ensure_reaper(self: &Arc<Self>) {
        // Called on every request: the common case is one load.
        if self.reaper.load(Ordering::SeqCst) {
            return;
        }
        if self.cfg.idle_unload.is_none() && self.cfg.memory_budget.is_none() && !self.reaper_wanted.load(Ordering::SeqCst) {
            return;
        }
        if self.reaper.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        // Memory budgets are checked at least every few seconds.
        let tick = move |(needs_budgets, idle): (bool, Option<Duration>)| match idle {
            Some(idle) if !needs_budgets => (idle / 4).clamp(Duration::from_millis(20), Duration::from_secs(15)),
            Some(idle) => (idle / 4).clamp(Duration::from_millis(20), MEMORY_CHECK),
            None => MEMORY_CHECK,
        };
        let guard = TaskGuard::new(&self.tasks);
        tokio::spawn(async move {
            let _guard = guard;
            let mut looked = Instant::now();
            loop {
                {
                    let Some(node) = weak.upgrade() else { return };
                    let residency = node.residency.clone();
                    let kick = node.reaper_kick.clone();
                    let mut kicked = std::pin::pin!(kick.notified());
                    // Registered before the budget check below, so a load after it is seen.
                    kicked.as_mut().enable();
                    // Re-planned every round: the short tick only while a budget applies.
                    let plan = node.reaper_plan();
                    drop(node);
                    let unloaded = residency.notified();
                    tokio::select! {
                        _ = tokio::time::sleep(tick(plan)) => {}
                        _ = unloaded => {}
                        // A budgeted cluster loaded: re-plan the tick.
                        _ = kicked => continue,
                    }
                }
                let Some(node) = weak.upgrade() else { return };
                for name in node.idle_with(node.cfg.idle_unload) {
                    node.unload(&name).await;
                }
                node.enforce_memory(0).await;
                if looked.elapsed() >= QUIET_LOOK {
                    looked = Instant::now();
                    let loaded: Vec<_> = node.clusters.read().values().filter_map(|s| s.get()).filter_map(|l| l.data.clone()).collect();
                    // (Beside this: unloads and budgets don't wait for storage.)
                    tokio::spawn(async move {
                        for data in loaded {
                            data.let_go_quiet(crate::persist::QUIET, crate::persist::QUIET_FILES).await;
                        }
                    });
                }
                // Stop when nothing is loaded; the next load starts a new reaper. (Write lock: an
                // opener passes through the map lock after publishing and before checking
                // `reaper`, so it either is seen here or sees `false`.)
                let map = node.clusters.write();
                if map.values().all(|s| !s.initialized()) {
                    node.reaper_wanted.store(false, Ordering::SeqCst);
                    node.reaper.store(false, Ordering::SeqCst);
                    return;
                }
            }
        });
    }

    /// Renews the leases of loaded clusters every [`lease_renew_period`]; a cluster whose
    /// lease is lost is dropped. Runs only while a leased cluster is loaded.
    fn ensure_renewer(self: &Arc<Self>) {
        // Called on every request of a leased cluster: a load, not a write, when running.
        if self.renewer.load(Ordering::SeqCst) || self.renewer.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        let guard = TaskGuard::new(&self.tasks);
        tokio::spawn(async move {
            let _guard = guard;
            loop {
                let ttl = {
                    let Some(n) = weak.upgrade() else { return };
                    let ttl = n.cfg.lease_ttl;
                    let residency = n.residency.clone();
                    drop(n);
                    let unloaded = residency.notified();
                    tokio::select! {
                        _ = tokio::time::sleep(lease_renew_period(ttl)) => {}
                        _ = unloaded => {}
                    }
                    ttl
                };
                let Some(node) = weak.upgrade() else { return };
                let Some(leases) = node.leases.get().cloned() else { return };
                let held: Vec<Arc<Loaded>> = {
                    let map = node.clusters.write();
                    let held: Vec<Arc<Loaded>> = map.values().filter_map(|s| s.get().cloned()).filter(|l| l.lease.is_some()).collect();
                    if held.is_empty() {
                        // Under the map lock: a load finishing after this sees `false` and
                        // starts a new renewer (`open` calls `ensure_renewer` once loaded).
                        node.renewer.store(false, Ordering::SeqCst);
                        return;
                    }
                    held
                };
                // One round trip for every lease the node holds (a fleet node may hold thousands).
                let batch: Vec<(String, u64)> = held.iter().map(|l| (l.name.to_string(), l.epoch())).collect();
                let sent = Instant::now();
                match leases.renew_many(&batch, node.node_id(), ttl).await {
                    Ok(renewed) => {
                        for (l, ok) in held.iter().zip(renewed) {
                            if ok {
                                if let Some(d) = &l.data {
                                    d.set_lease_deadline(Some(lease_deadline(sent, ttl)));
                                }
                            } else {
                                tracing::warn!(cluster = &*l.name, epoch = l.epoch(), "lost the cluster's lease; dropping it");
                                // Only this instance: one reloaded since holds a new lease.
                                node.unload_with(&l.name, false, Some(l)).await;
                            }
                        }
                    }
                    Err(e) => {
                        // The deadline stops acknowledgements on its own; keep trying.
                        tracing::warn!(clusters = held.len(), error = %e, "renewing the node's leases failed");
                    }
                }
            }
        });
    }

    /// Whether the idle reaper is running (it only runs while clusters are loaded).
    pub fn reaper_running(&self) -> bool {
        self.reaper.load(Ordering::SeqCst)
    }

    /// Finds, authenticates and admits a request, permits included: the returned lease routes
    /// it to its cluster.
    pub async fn admit(self: &Arc<Self>, req: &EsRequest, sni: Option<&str>) -> Result<Lease, Rejected> {
        let mut lease = self.enter(req, sni).await?;
        lease.acquire(req).await?;
        Ok(lease)
    }

    /// Finds and authenticates a request from roll itself (in process: not on the data plane,
    /// so no IP allowlist applies) and pins its cluster, as [`Node::enter_from`] does.
    pub async fn enter(self: &Arc<Self>, req: &EsRequest, sni: Option<&str>) -> Result<Lease, Rejected> {
        self.enter_from(req, sni, Origin::Internal).await.map_err(|r| match r {
            Refused::Rejected(r) | Refused::Throttled(r, _) => r,
            // An in-process request is admitted by every allowlist.
            Refused::Filtered => Rejected { error: EsError::new(403, "security_exception", "forbidden"), dialect: Dialect::Elasticsearch },
        })
    }

    /// The CORS settings of the cluster a request with an `Origin` names, read as
    /// [`Node::enter_from`] names it, without authenticating it or waking the cluster (a
    /// preflight carries no credentials: it names its cluster by the `Host` label under the
    /// node's domain). `Ok(None)`: no such cluster, or its CORS is off. `Err`: the cluster's IP
    /// allowlist refuses `origin` ([`Refused::Filtered`]), which is answered first.
    pub async fn cors_of(self: &Arc<Self>, req: &EsRequest, sni: Option<&str>, origin: Origin) -> Result<Option<Arc<crate::cors::Cors>>, Refused> {
        let name = match &self.cfg.default_cluster {
            Some(n) => n.clone(),
            None => {
                let host = sni
                    .and_then(|s| auth::host_label(s, self.cfg.domain.as_deref()))
                    .or_else(|| req.header("host").and_then(|h| auth::host_label(h, self.cfg.domain.as_deref())));
                let presented = auth::parse_authorization(req.header("authorization")).unwrap_or(Presented::None);
                match auth::claim(&presented, host.as_deref()) {
                    Some(c) => c.cluster,
                    None => return Ok(None),
                }
            }
        };
        let spec = match self.get_loaded(&name) {
            Some(l) => l.spec(),
            None => match Box::pin(self.catalog.lookup(&name)).await {
                Ok(Some(s)) => Arc::new(s),
                // (Can't be told: the request is, as any other.)
                Ok(None) | Err(_) => return Ok(None),
            },
        };
        if !spec.ip_allowlist.admits(origin) {
            return Err(Refused::Filtered);
        }
        Ok(spec.cors.clone())
    }

    /// Finds and authenticates a request and pins its cluster (loading it if needed), without
    /// taking a concurrency permit yet ([`Lease::acquire`]). Applies the request rate.
    ///
    /// The cluster's IP allowlist is checked against `origin` first, before its credentials and
    /// before a sleeping cluster wakes: a refused address learns nothing from its credentials
    /// and costs nothing ([`Refused::Filtered`]). A request that names no cluster that exists is
    /// refused (401) as before.
    pub async fn enter_from(self: &Arc<Self>, req: &EsRequest, sni: Option<&str>, origin: Origin) -> Result<Lease, Refused> {
        self.enter_seeing(req, sni, origin, &mut None).await
    }

    /// [`Node::enter_from`], also handing back the CORS settings of the cluster it found
    /// (`seen`, once its IP allowlist admitted `origin`), so a refusal can carry CORS headers
    /// without reading the catalog again.
    pub async fn enter_seeing(self: &Arc<Self>, req: &EsRequest, sni: Option<&str>, origin: Origin, seen: &mut Option<Arc<crate::cors::Cors>>) -> Result<Lease, Refused> {
        crate::process::note_activity();
        let reject = |error: EsError| Rejected { error, dialect: Dialect::Elasticsearch };
        let presented;
        let mut host_cluster = None;
        let claim = match &self.cfg.default_cluster {
            Some(_) => {
                presented = Presented::None;
                None
            }
            None => {
                presented = auth::parse_authorization(req.header("authorization")).map_err(|m| Refused::Rejected(reject(malformed(m))))?;
                host_cluster = sni
                    .and_then(|s| auth::host_label(s, self.cfg.domain.as_deref()))
                    .or_else(|| req.header("host").and_then(|h| auth::host_label(h, self.cfg.domain.as_deref())));
                Some(auth::claim(&presented, host_cluster.as_deref()))
            }
        };
        // Why the cluster refused a derived key, from its one verification: said only once its
        // signature verified (`derived::authenticate`), so it never names a cluster or a key to
        // someone without the secret.
        let derived_why: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
        let failed = || {
            let e = match &presented {
                Presented::None => unauthorized(format!("missing authentication credentials for REST request [{}]", req.uri)),
                // Elasticsearch says "invalid credentials for API key [id]" for a known id with a
                // wrong secret; one answer for both keeps cluster and key names unprobeable.
                Presented::ApiKey { id, .. } => {
                    unauthorized(ANONYMOUS_REFUSED.into()).with_meta("additional_unsuccessful_credentials", format!("API key: unable to find apikey with id {id}"))
                }
                Presented::Basic { user, .. } => unauthorized(format!("unable to authenticate user [{user}] for REST request [{}]", req.uri)),
                Presented::Bearer(_) => unauthorized(ANONYMOUS_REFUSED.into()).with_meta("additional_unsuccessful_credentials", "oauth2 token: invalid token"),
                Presented::Derived(_) => unauthorized(ANONYMOUS_REFUSED.into())
                    .with_meta("additional_unsuccessful_credentials", derived_why.lock().clone().unwrap_or_else(|| "API key: derived key refused".into())),
            };
            reject(e)
        };
        let claim = match claim {
            None => None,
            Some(Some(c)) => Some(c),
            Some(None) => return Err(failed().into()),
        };
        let name = match (&claim, &self.cfg.default_cluster) {
            (Some(c), _) => c.cluster.as_str(),
            (None, Some(name)) => name.as_str(),
            (None, None) => return Err(failed().into()),
        };
        // Its own address: the host label (or SNI) names the cluster the request runs on, or the
        // node serves only it. A client steers it through `Host`, which is harmless: it only
        // picks the format of a new key's `encoded`, never what any credential reaches.
        let own_address = host_cluster.as_deref() == Some(name) || self.cfg.default_cluster.is_some();
        // Credentials that aren't the cluster's own may be a principal of the cluster's
        // security (native user, API key, access token): checked once the cluster is loaded.
        let native = claim.as_ref().and_then(|c| auth::native_authorization(&presented, c, host_cluster.as_deref()));
        // A linked remote cluster's request (roll's own, never a client's: the header is
        // ignored from anyone else) authenticates with a cross-cluster key of this cluster.
        let link = match origin {
            Origin::Internal => req.header(search_es::remote::links::REMOTE_ACCESS_HEADER).map(str::to_string),
            _ => None,
        };
        // A principal of the cluster's security, and with it the rate limit of a browser key.
        let native_principal = |loaded: &Loaded| {
            native.as_deref().and_then(|h| match (&link, &presented) {
                (Some(access), _) => search_es::xpack::security::authenticate_native_link(&loaded.cluster, h, access),
                (None, Presented::Derived(token)) => match search_es::xpack::security::derived::authenticate(&loaded.cluster, token) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        let why = e.meta().iter().find(|(k, _)| k == "additional_unsuccessful_credentials").and_then(|(_, v)| v.as_str()).map(str::to_string);
                        *derived_why.lock() = why;
                        None
                    }
                },
                (None, _) => search_es::xpack::security::authenticate_native(&loaded.cluster, h, req.header(search_es::xpack::security::jwt::CLIENT_AUTH_HEADER)),
            })
        };
        // Fast path: a loaded cluster checks against its shared description, no catalog read.
        if let Some(loaded) = self.get_loaded(name) {
            let spec = loaded.spec();
            if !spec.ip_allowlist.admits(origin) {
                return Err(Refused::Filtered);
            }
            *seen = spec.cors.clone();
            let mut via_native = false;
            let mut key_limit = None;
            if let Some(c) = &claim
                && !auth::verify(&spec, c)
            {
                // A `jwt` realm's keys, fetched first if due (authentication never fetches).
                search_es::xpack::security::jwt::prepare(&loaded.cluster, native.as_deref()).await;
                let principal = self.in_turn(&loaded, native.as_deref(), origin, || native_principal(&loaded)).await?;
                let k = match principal.map(|p| browser_key(&loaded, &p, req)) {
                    Some(Ok(k)) => k,
                    refused => {
                        count_browser_refusal(&loaded, &presented, Some(c), refused, req, origin);
                        self.audit_refusal(name, &spec, Some(&*loaded), req, &presented, Some(c));
                        return Err(failed().into());
                    }
                };
                key_limit = k;
                via_native = true;
            }
            // Draining (SIGTERM): nothing new starts, so the requests in flight finish and the
            // cluster flushes and hands its lease over instead of being starved by a steady
            // stream of requests. Refused before running: the proxy resends it to the next owner.
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err(Rejected { error: EsError::new(503, "node_closed_exception", "node is shutting down"), dialect: spec.dialect }.into());
            }
            spend_cap(&spec, req, origin, link.is_some(), true, failed)?;
            // Otherwise it is being unloaded: wake it again below.
            if let Ok(mut lease) = self.pin(loaded, spec.dialect) {
                lease.own_address = own_address;
                if via_native {
                    lease.native_auth = native.clone();
                    lease.derived = key_limit.as_ref().and_then(|b: &BrowserAuth| b.derived.clone());
                    lease.link = link.clone();
                } else {
                    lease.user = claim.as_ref().map(authenticated_user);
                }
                return self.admitted(lease, req, key_limit, origin);
            }
        }
        let spec = match self.catalog.lookup(name).await {
            Ok(Some(spec)) => spec,
            Ok(None) if self.cfg.default_cluster.is_some() => ClusterSpec::new(name.to_string()),
            Ok(None) => return Err(failed().into()),
            Err(e) => return Err(unread(name, &e).into()),
        };
        if !spec.ip_allowlist.admits(origin) {
            return Err(Refused::Filtered);
        }
        *seen = spec.cors.clone();
        let mut via_native = false;
        if let Some(c) = &claim
            && !auth::verify(&spec, c)
        {
            if native.is_none() {
                self.audit_refusal(name, &spec, None, req, &presented, Some(c));
                return Err(failed().into());
            }
            via_native = true;
        }
        // Never woken past its cap: a refused request costs nothing. Credentials only a loaded
        // cluster checks are verified against its own API keys as it was unloaded at the cap
        // (`capped_keys`); any other is unverified here.
        let verified = !via_native
            || (spec.spend_capped.is_some()
                && native.as_deref().is_some_and(|h| {
                    // Cloned out of the lock (two `Arc`s): the hash is checked without holding it.
                    let kept = self.capped_keys.lock().get(name).filter(|(cid, _)| *cid == spec.catalog_id).map(|(_, k)| k.clone());
                    kept.is_some_and(|k| k.verifies(h))
                }));
        spend_cap(&spec, req, origin, link.is_some(), verified, failed)?;
        let dialect = spec.dialect;
        // An address whose passwords aren't checked for now wakes nothing with another.
        if via_native && matches!(presented, Presented::Basic { .. }) {
            self.passwords.may(origin).map_err(|l| too_many_passwords(l, dialect))?;
        }
        loop {
            let loaded = self.open(spec.clone()).await.map_err(|e| {
                let error = match e.downcast_ref::<OpenError>() {
                    Some(o) => o.error.clone(),
                    None => {
                        tracing::warn!(cluster = spec.name, error = %format!("{e:#}"), "cluster could not be loaded");
                        EsError::new(503, "cluster_block_exception", format!("cluster could not be loaded: {e:#}"))
                    }
                };
                Refused::Rejected(Rejected { error, dialect })
            })?;
            let mut key_limit = None;
            if via_native {
                search_es::xpack::security::jwt::prepare(&loaded.cluster, native.as_deref()).await;
                let principal = self.in_turn(&loaded, native.as_deref(), origin, || native_principal(&loaded)).await?;
                let k = match principal.map(|p| browser_key(&loaded, &p, req)) {
                    Some(Ok(k)) => k,
                    refused => {
                        count_browser_refusal(&loaded, &presented, claim.as_ref(), refused, req, origin);
                        self.audit_refusal(name, &spec, Some(&*loaded), req, &presented, claim.as_ref());
                        return Err(failed().into());
                    }
                };
                key_limit = k;
            }
            match self.pin(loaded, dialect) {
                Ok(mut lease) => {
                    lease.own_address = own_address;
                    if via_native {
                        lease.native_auth = native.clone();
                        lease.derived = key_limit.as_ref().and_then(|b: &BrowserAuth| b.derived.clone());
                        lease.link = link.clone();
                    } else {
                        lease.user = claim.as_ref().map(authenticated_user);
                    }
                    return self.admitted(lease, req, key_limit, origin);
                }
                Err(()) => tokio::task::yield_now().await,
            }
        }
    }

    /// `f`, which finds who the cluster's own credentials `native` are: once it's its turn if it has to hash a password.
    async fn in_turn<T>(&self, loaded: &Loaded, native: Option<&str>, origin: Origin, f: impl FnOnce() -> Option<T>) -> Result<Option<T>, Refused> {
        if !native.is_some_and(|h| search_es::xpack::security::costs_a_hash(&loaded.cluster, h)) {
            return Ok(f());
        }
        let turn = self.passwords.check(&loaded.name, origin).await.map_err(|l| too_many_passwords(l, loaded.spec().dialect))?;
        let who = turn.run(f);
        if who.is_none() {
            turn.refused();
        }
        Ok(who)
    }

    /// Records in cluster `name`'s audit log that the node refused `req`'s credentials: as the
    /// loaded cluster asks, or as it last asked when it was loaded here (its defaults if never).
    /// Only a Basic user name is read from the credentials.
    fn audit_refusal(&self, name: &str, spec: &ClusterSpec, loaded: Option<&Loaded>, req: &EsRequest, presented: &Presented, claim: Option<&auth::Claim>) {
        use search_es::xpack::security::audit;
        let user = match presented {
            Presented::Basic { user, .. } => Some(claim.and_then(|c| c.user.clone()).unwrap_or_else(|| user.clone())),
            _ => None,
        };
        let snap = match loaded {
            Some(l) => audit::snapshot(&l.cluster),
            None => self.audit.remembered(name, spec.catalog_id.as_deref()).unwrap_or_else(|| Arc::new(audit::Snapshot::defaults(spec.dialect, name, &stable_node_id(name), &self.cfg.node_name))),
        };
        audit::failed_login(&audit::AuditLog(self.audit.clone()), &snap, req, user.as_deref());
    }

    /// Cluster `name` as loaded here, if it is the one with catalog id `catalog_id` (a deleted
    /// cluster's name may be another's by now).
    pub fn loaded_as(&self, name: &str, catalog_id: Option<&str>) -> Option<Arc<Loaded>> {
        self.get_loaded(name).filter(|l| catalog_id.is_none() || l.spec().catalog_id.as_deref() == catalog_id)
    }

    /// Records one of roll's control-plane actions on cluster `name` (catalog id `catalog_id`) in
    /// its audit log, kept under `under` (the name, or the one a deleted cluster's storage has):
    /// with the loaded cluster's ids, or a sleeping one's as it last had them here, never those of
    /// another cluster that took the name since. Never wakes the cluster.
    pub fn audit_control(&self, under: &str, name: &str, dialect: Dialect, catalog_id: Option<&str>, ev: &search_es::xpack::security::audit::ControlEvent) {
        use search_es::xpack::security::audit;
        let snap = match self.loaded_as(name, catalog_id) {
            Some(l) => audit::snapshot(&l.cluster),
            None => self.audit.remembered(name, catalog_id).unwrap_or_else(|| Arc::new(audit::Snapshot::defaults(dialect, name, &stable_node_id(name), &self.cfg.node_name))),
        };
        audit::control(&audit::AuditLog(self.audit.clone()), under, &snap.origin, ev);
    }

    /// Counts a request in flight on `loaded`, unless it is being unloaded (the residency
    /// protocol in the module docs: count first, then check `closed`).
    fn pin(self: &Arc<Self>, loaded: Arc<Loaded>, dialect: Dialect) -> Result<Lease, ()> {
        loaded.in_flight.fetch_add(1, Ordering::SeqCst);
        let lease = Lease {
            loaded,
            node: self.clone(),
            permit: None,
            slots: None,
            admitted: Mutex::new(None),
            bytes: Reservation::none(),
            dialect,
            user: None,
            native_auth: None,
            derived: None,
            link: None,
            own_address: false,
            since: None,
            streams: false,
            searches: None,
            browser: None,
        };
        if lease.loaded.closed.load(Ordering::SeqCst) {
            // Unloaded (or being unloaded) under us: the lease's drop uncounts it.
            return Err(());
        }
        lease.loaded.last_used.store(self.now_ms(), Ordering::SeqCst);
        // One atomic load each when running (a lost reaper or renewer is restarted here).
        self.ensure_reaper();
        if lease.loaded.lease.is_some() {
            self.ensure_renewer();
        }
        Ok(lease)
    }

    /// Applies the cluster's request rate to a pinned request, then a browser key's own
    /// (`key`, per key and per client address; roll's own requests aren't counted).
    fn admitted(&self, mut lease: Lease, req: &EsRequest, key: Option<BrowserAuth>, origin: Origin) -> Result<Lease, Refused> {
        use crate::browser::Reason;
        // A browser key's request, counted in its usage (roll's own aren't).
        let counted = key.as_ref().filter(|_| !matches!(origin, Origin::Internal));
        let count = |why: Option<Reason>| {
            if let Some(k) = counted {
                lease.loaded.count_browser(&k.id, true, why, k.user.as_ref().map(|(u, _)| u.as_str()), req.header("origin"));
            }
        };
        let rate = lease.loaded.rate.lock();
        if let Some(r) = &*rate
            && !r.try_take()
        {
            count(Some(Reason::Cluster));
            Lease::refused(&lease.loaded, req);
            return Err(Refused::Rejected(Rejected {
                error: EsError::too_many_requests(format!(
                    "rejected execution of REST request [{} {}]: cluster [{}] exceeds its rate of [{}] requests per second",
                    req.method,
                    req.uri,
                    lease.loaded.name,
                    r.rate()
                )),
                dialect: lease.dialect,
            }));
        }
        drop(rate);
        if let Some(BrowserAuth { id, limit, user, .. }) = key {
            let ip = match origin {
                Origin::Client(ip) => Some(ip),
                Origin::Internal => return Ok(lease),
                Origin::Unknown => None,
            };
            let ceiling = lease.loaded.spec().browser_per_minute.unwrap_or(crate::browser::DEFAULT_CLUSTER_PER_MINUTE);
            if let Err((retry_after, why)) = lease.loaded.browser.check(&id, ip, user.as_ref().map(|(u, n)| (u.as_str(), *n)), limit, ceiling, 1) {
                lease.loaded.count_browser(&id, true, Some(why), user.as_ref().map(|(u, _)| u.as_str()), req.header("origin"));
                Lease::refused(&lease.loaded, req);
                let error = EsError::too_many_requests(format!(
                    "rejected execution of REST request [{} {}]: API key [{id}] exceeds its rate of [{}] requests per minute{}{}",
                    req.method,
                    req.uri,
                    limit.per_minute,
                    limit.per_ip_per_minute.map(|n| format!(" and [{n}] per client address")).unwrap_or_default(),
                    user.as_ref().map(|(u, n)| format!(" or [{n}] for user [{u}]")).unwrap_or_default()
                ));
                return Err(Refused::Throttled(Rejected { error, dialect: lease.dialect }, retry_after));
            }
            // Browser requests running at once: the key's own cap, and a quarter of the cluster's
            // permits (at least 4) but never more than half, so the owner's clients always find
            // one (a cluster of one permit runs no browser request).
            let mif = lease.loaded.spec().max_in_flight as u64;
            let per_cluster = (mif / 4).max(4).min(mif / 2);
            if !lease.loaded.browser.enter(&id, limit.max_concurrent, per_cluster) {
                lease.loaded.count_browser(&id, true, Some(Reason::Concurrency), user.as_ref().map(|(u, _)| u.as_str()), req.header("origin"));
                // Refused: the token its admission took goes back.
                lease.loaded.browser.refund(&id, ip, user.as_ref().map(|(u, _)| u.as_str()), limit, 1);
                Lease::refused(&lease.loaded, req);
                let error = EsError::too_many_requests(format!(
                    "rejected execution of REST request [{} {}]: API key [{id}] already runs [{}] requests at once, or the cluster's browser keys [{per_cluster}]",
                    req.method, req.uri, limit.max_concurrent
                ));
                return Err(Refused::Throttled(Rejected { error, dialect: lease.dialect }, 1));
            }
            lease.loaded.count_browser(&id, true, None, user.as_ref().map(|(u, _)| u.as_str()), None);
            let max_body = browser_body_cap(&lease.loaded, &id);
            lease.browser = Some(BrowserCharge { id, max_body });
        }
        Ok(lease)
    }

    /// Handles a complete request (tests and embedders without the HTTP layer).
    pub async fn handle(self: &Arc<Self>, req: EsRequest) -> EsResponse {
        match self.enter(&req, None).await {
            Ok(mut lease) => {
                let max = lease.max_body_bytes(self);
                if req.body.len() > max {
                    return search_es::rest::error_response(&EsError::content_too_long(req.body.len() as u64, max as u64), &req, lease.loaded.spec().dialect);
                }
                if let Err(r) = lease.reserve_body(&req, req.body.len()) {
                    return search_es::rest::error_response(&r.error, &req, r.dialect);
                }
                lease.acquire_and_serve(req).await
            }
            Err(r) => search_es::rest::error_response(&r.error, &req, r.dialect),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.clusters.get_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{MemoryStores, StaticCatalog};
    use base64::Engine;

    fn node(cfg: NodeConfig) -> (Arc<Node>, Arc<StaticCatalog>) {
        let catalog = Arc::new(StaticCatalog::new());
        catalog.insert(ClusterSpec::new("c1").with_password("pw1"));
        catalog.insert(ClusterSpec::new("c2").with_password("pw2"));
        (Node::new(catalog.clone(), Arc::new(MemoryStores::new()), cfg), catalog)
    }

    fn basic(u: &str, p: &str) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")))
    }

    fn req(uri: &str, auth: Option<String>) -> EsRequest {
        let mut r = EsRequest::new("GET", uri);
        if let Some(a) = auth {
            r.headers.push(("Authorization".into(), a));
        }
        r
    }

    #[tokio::test]
    async fn routes_by_credentials() {
        let (n, _) = node(NodeConfig::default());
        let r = n.handle(req("/", Some(basic("c1", "pw1")))).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body_json().get("cluster_name").and_then(|v| v.as_str()), Some("c1"));
        let r = n.handle(req("/", Some("Bearer c2_pw2".into()))).await;
        assert_eq!(r.body_json().get("cluster_name").and_then(|v| v.as_str()), Some("c2"));
        let r = n.handle(req("/", Some(basic("c1", "nope")))).await;
        assert_eq!(r.status, 401);
        assert_eq!(r.body_json().pointer(&["error", "reason"]).and_then(|v| v.as_str()), Some("unable to authenticate user [c1] for REST request [/]"));
        assert!(r.headers.iter().any(|(k, v)| k == "WWW-Authenticate" && v == "ApiKey"));
        let r = n.handle(req("/_cluster/health", None)).await;
        assert_eq!(r.status, 401);
        assert_eq!(
            r.body_json().pointer(&["error", "reason"]).and_then(|v| v.as_str()),
            Some("missing authentication credentials for REST request [/_cluster/health]")
        );
        // Unknown clusters fail like wrong passwords.
        let r = n.handle(req("/", Some(basic("zz", "pw1")))).await;
        assert_eq!(r.status, 401);
    }

    #[tokio::test]
    async fn idle_unload_and_wake() {
        let cfg = NodeConfig { idle_unload: Some(Duration::from_millis(80)), ..NodeConfig::default() };
        let (n, _) = node(cfg);
        assert!(!n.reaper_running());
        let mut r = EsRequest::json("PUT", "/idx", "{}");
        r.headers.push(("Authorization".into(), basic("c1", "pw1")));
        assert_eq!(n.handle(r).await.status, 200);
        assert_eq!(n.loaded(), vec!["c1".to_string()]);
        assert!(n.reaper_running());
        assert_eq!(n.background_tasks(), 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !n.loaded().is_empty() || n.reaper_running() || n.background_tasks() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cluster unloads and the reaper stops");
        // Waking keeps the metadata.
        let r = n.handle(req("/idx", Some(basic("c1", "pw1")))).await;
        assert_eq!(r.status, 200);
    }

    /// A cluster nobody uses still sleeps at its idle timeout while a `roll_stream` connector reads
    /// a topic that never runs dry: the sync isn't a use of it, so it stops after its page.
    /// (It has a timeout only once the sync is under way: how many pages fit into one is the machine's.)
    #[tokio::test]
    async fn a_stream_sync_never_keeps_an_idle_cluster_awake() {
        use search_es::xpack::entsearch::sync::stream::{Batch, Failure, LINK_HEADER, Link, Read, Record, RollStreams, Streams};
        struct Endless(std::sync::atomic::AtomicI64);
        #[async_trait::async_trait]
        impl RollStreams for Endless {
            async fn resolve(&self, s: &str, _t: &str) -> Result<String, Failure> {
                Ok(s.into())
            }
            async fn reaches(&self, _m: &str, _s: &str) -> bool {
                true
            }
            async fn read(&self, _m: &str, _s: &str, _t: &str, _r: &Read) -> Result<Batch, Failure> {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let o = self.0.fetch_add(1, Ordering::SeqCst);
                let record = Record { partition: 0, offset: o, timestamp: 0, key: None, key_binary: false, value: Some(r#"{"n":1}"#.into()), binary: false, oversize: false };
                Ok(Batch { records: vec![record], cursor: format!("0.{}", o + 1) })
            }
        }
        let endless = Arc::new(Endless(Default::default()));
        // In memory only here: the node may let what it indexed go when the cluster sleeps.
        let cfg = NodeConfig { idle_unload: None, streams: Some(Streams(endless.clone())), unload_memory_only: true, ..NodeConfig::default() };
        let (n, _) = node(cfg);
        let call = |method: &str, uri: &str, body: &str, link: bool| {
            let mut r = EsRequest::json(method, uri, body.to_string());
            r.headers.push(("Authorization".into(), basic("c1", "pw1")));
            if link {
                r.headers.push((LINK_HEADER.into(), Link { maker: "operator".into(), stream: "st".into(), topic: "t".into() }.to_json()));
            }
            r
        };
        assert!(n.handle(call("PUT", "/_connector/feed", r#"{"index_name":"content-feed","is_native":true,"service_type":"roll_stream"}"#, true)).await.status < 300);
        assert!(n.handle(call("PUT", "/_connector/feed/_configuration", r#"{"values":{"stream":"st","topic":"t"}}"#, false)).await.status < 300);
        assert!(n.handle(call("POST", "/_connector/_sync_job", r#"{"id":"feed"}"#, false)).await.status < 300);
        // (Longer than any of it takes: only a hang gets there.)
        let hangs = Duration::from_secs(60);
        let reads = || endless.0.load(Ordering::SeqCst);
        tokio::time::timeout(hangs, async {
            while reads() < 3 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("it reads: {} pages", reads()));
        let c1 = n.get_loaded("c1").expect("nothing lets it go yet");
        assert!(c1.cluster.xpack.connector_syncs.only_streams(), "the sync is under way");
        // Nobody uses the cluster from here on, and it goes to sleep all the same.
        let mut spec = ClusterSpec::new("c1").with_password("pw1");
        spec.idle_unload = Some(Duration::from_millis(300));
        n.update_spec(spec);
        n.ensure_reaper();
        let slept = tokio::time::timeout(hangs, async {
            while !n.loaded().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if slept.is_err() {
            // (Looked at before the request below, which would wake it.)
            let (loaded, reads) = (n.loaded(), reads());
            let jobs = n.handle(call("GET", "/_connector/_sync_job", "", false)).await;
            panic!("still loaded {loaded:?} after {reads} reads: {}", String::from_utf8_lossy(&jobs.body));
        }
        assert!(!c1.cluster.xpack.connector_syncs.busy(), "its sync stopped first");
    }

    #[tokio::test]
    async fn credential_rotation_reaches_loaded_clusters() {
        let (n, _) = node(NodeConfig::default());
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        n.update_spec(ClusterSpec::new("c1").with_password("rotated"));
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 401);
        assert_eq!(n.handle(req("/", Some(basic("c1", "rotated")))).await.status, 200);
    }

    #[tokio::test]
    async fn dev_mode_needs_no_auth() {
        let cfg = NodeConfig { default_cluster: Some("dev".into()), ..NodeConfig::default() };
        let (n, _) = node(cfg);
        let r = n.handle(req("/", None)).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body_json().get("cluster_name").and_then(|v| v.as_str()), Some("dev"));
    }

    /// What runs on a cluster that moves is told to end, and what waits for its turn doesn't begin then. No search answers with a part
    /// of what it was asked for as if that were all.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cluster_that_moves_ends_what_runs_and_what_waits() {
        let catalog = Arc::new(StaticCatalog::new());
        let mut spec = ClusterSpec::new("c");
        spec.max_in_flight = 3;
        catalog.insert(spec);
        let n = Node::new(catalog, Arc::new(MemoryStores::new()), NodeConfig { default_cluster: Some("c".into()), ..NodeConfig::default() });
        let ask = |method: &str, uri: &str, body: String| {
            let (n, r) = (n.clone(), EsRequest::json(method, uri, body));
            tokio::spawn(async move { n.handle(r).await })
        };
        // Two indices are searched through at once, the third takes minutes.
        for (index, docs) in [("quick-a", 1), ("quick-b", 1), ("slow", 2000)] {
            let bulk: String = (0..docs).map(|i| format!("{{\"index\":{{\"_index\":\"{index}\"}}}}\n{{\"n\":{i}}}\n")).collect();
            assert_eq!(ask("POST", "/_bulk?refresh=true", bulk).await.unwrap().status, 200);
        }
        let query = r#"{"query":{"script_score":{"query":{"match_all":{}},"script":{"source":"double x = 0; for (int i = 0; i < 300000; i++) { x += i % 7; } return 1;"}}}}"#;
        let runs = [
            ask("POST", "/quick-a,quick-b,slow/_search", query.into()),
            ask("POST", "/_msearch", format!("{{\"index\":\"quick-a\"}}\n{{}}\n{{\"index\":\"slow\"}}\n{query}\n")),
            ask("POST", "/quick-a,slow/_count", r#"{"query":{"script":{"script":{"source":"double x = 0; for (int i = 0; i < 300000; i++) { x += i % 7; } return x > 0;"}}}}"#.into()),
        ];
        tokio::time::sleep(Duration::from_millis(700)).await;
        let waits = [ask("POST", "/slow/_search", query.into()), ask("PUT", "/quick-a/_doc/new", "{}".into())];
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(runs.iter().chain(&waits).all(|r| !r.is_finished()) && !n.hand_over("c").await, "they run, or wait");
        let began = Instant::now();
        while !n.hand_over("c").await {
            n.end_requests("c");
            assert!(began.elapsed() < Duration::from_secs(20), "it is still in use");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for r in runs.into_iter().chain(waits) {
            let r = r.await.unwrap();
            let said = String::from_utf8_lossy(&r.body);
            assert!(r.status == 503 && said.contains("is moving to another node"), "{} {said}", r.status);
            assert!(r.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("retry-after") && v == "1"), "{:?}", r.headers);
        }
    }

    #[tokio::test]
    async fn in_flight_limit() {
        let catalog = Arc::new(StaticCatalog::new());
        let mut spec = ClusterSpec::new("c");
        spec.max_in_flight = 1;
        catalog.insert(spec);
        let n = Node::new(catalog, Arc::new(MemoryStores::new()), NodeConfig { default_cluster: Some("c".into()), ..NodeConfig::default() });
        let r = req("/", None);
        let a = n.admit(&r, None).await.unwrap();
        // One may wait…
        let n2 = n.clone();
        let waiting = tokio::spawn(async move { n2.admit(&req("/", None), None).await.is_ok() });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // …the next is rejected.
        let e = n.admit(&r, None).await.err().unwrap();
        assert_eq!(e.error.status, 429);
        drop(a);
        assert!(waiting.await.unwrap());
    }

    #[tokio::test]
    async fn request_rate_limit() {
        let catalog = Arc::new(StaticCatalog::new());
        let mut spec = ClusterSpec::new("c");
        spec.max_requests_per_second = Some(2.0);
        catalog.insert(spec);
        let n = Node::new(catalog, Arc::new(MemoryStores::new()), NodeConfig { default_cluster: Some("c".into()), ..NodeConfig::default() });
        assert_eq!(n.handle(req("/", None)).await.status, 200);
        assert_eq!(n.handle(req("/", None)).await.status, 200);
        let r = n.handle(req("/", None)).await;
        assert_eq!(r.status, 429);
        assert_eq!(r.body_json().pointer(&["error", "type"]).and_then(|v| v.as_str()), Some("es_rejected_execution_exception"));
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(n.handle(req("/", None)).await.status, 200);
    }

    fn limited(max: usize) -> Arc<Node> {
        let catalog = Arc::new(StaticCatalog::new());
        let mut spec = ClusterSpec::new("c");
        spec.max_in_flight = max;
        catalog.insert(spec);
        // The node-wide cap defaults to twice the CPUs: on one CPU it would queue a third request
        // that these tests of the cluster's own limit hold at once.
        Node::new(catalog, Arc::new(MemoryStores::new()), NodeConfig { default_cluster: Some("c".into()), max_running: 64, ..NodeConfig::default() })
    }

    #[tokio::test]
    async fn cancelled_waiters_leave_the_queue() {
        let n = limited(2);
        let r = req("/", None);
        let held = [n.admit(&r, None).await.unwrap(), n.admit(&r, None).await.unwrap()];
        // Two requests queue, then their clients go away (the futures are dropped).
        let mut waiters = Vec::new();
        for _ in 0..2 {
            let n2 = n.clone();
            waiters.push(tokio::spawn(async move { n2.admit(&req("/", None), None).await.is_ok() }));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let loaded = n.get_loaded("c").unwrap();
        assert_eq!(loaded.waiting.load(Ordering::SeqCst), 2);
        for w in &waiters {
            w.abort();
        }
        for w in waiters {
            let _ = w.await;
        }
        assert_eq!(loaded.waiting.load(Ordering::SeqCst), 0);
        assert_eq!(loaded.in_flight(), 2);
        // The queue has room again.
        let n2 = n.clone();
        let queued = tokio::spawn(async move { n2.admit(&req("/", None), None).await.is_ok() });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(held);
        assert!(queued.await.unwrap());
        assert_eq!(loaded.waiting.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn requests_never_run_on_an_unloaded_cluster() {
        let n = limited(64);
        let r = req("/", None);
        for _ in 0..300 {
            drop(n.admit(&r, None).await.unwrap());
            let n2 = n.clone();
            let unload = tokio::spawn(async move { n2.unload("c").await });
            let n3 = n.clone();
            let enter = tokio::spawn(async move {
                let lease = n3.enter(&req("/", None), None).await.unwrap();
                // While the lease lives, its cluster is the loaded one and stays open.
                tokio::task::yield_now().await;
                let current = n3.get_loaded("c");
                let ok = !lease.loaded.closed.load(Ordering::SeqCst) && current.is_some_and(|c| Arc::ptr_eq(&c, &lease.loaded));
                drop(lease);
                ok
            });
            let _ = unload.await.unwrap();
            assert!(enter.await.unwrap());
        }
        // Transition locks don't accumulate.
        assert_eq!(n.transition_locks(), 0);
    }

    #[tokio::test]
    async fn max_in_flight_changes_apply_live() {
        let n = limited(2);
        let r = req("/", None);
        let a = n.admit(&r, None).await.unwrap();
        let b = n.admit(&r, None).await.unwrap();
        let loaded = n.get_loaded("c").unwrap();
        assert_eq!(loaded.permits.available_permits(), 0);
        // Raised: a third runs at once.
        let mut spec = (*loaded.spec()).clone();
        spec.max_in_flight = 3;
        n.update_spec(spec.clone());
        let c = n.admit(&r, None).await.unwrap();
        // Lowered to 1 with three out: they are retired as they come back, until one is left.
        spec.max_in_flight = 1;
        n.update_spec(spec.clone());
        assert_eq!(loaded.permit_debt.load(Ordering::SeqCst), 2);
        drop(a);
        drop(b);
        assert_eq!(loaded.permits.available_permits(), 0);
        assert_eq!(loaded.permit_debt.load(Ordering::SeqCst), 0);
        drop(c);
        assert_eq!(loaded.permits.available_permits(), 1);
        // Raised again while a debt is owed: the debt is cancelled first.
        let a = n.admit(&r, None).await.unwrap();
        spec.max_in_flight = 0; // treated as 1: no change
        n.update_spec(spec.clone());
        assert_eq!(loaded.permits.available_permits(), 0);
        drop(a);
        assert_eq!(loaded.permits.available_permits(), 1);
        // Same instance throughout: no reload happened.
        assert!(Arc::ptr_eq(&loaded, &n.get_loaded("c").unwrap()));
        assert_eq!(n.wakes.load(Ordering::Relaxed), 1);
    }

    /// A store whose metadata read waits until released, to hold a load in progress.
    struct SlowStores {
        inner: MemoryStores,
        gate: Arc<tokio::sync::Notify>,
        started: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl StoreProvider for SlowStores {
        async fn meta_store(&self, cluster: &str) -> anyhow::Result<Arc<dyn search_es::MetaStore>> {
            self.started.notify_one();
            self.gate.notified().await;
            self.inner.meta_store(cluster).await
        }
        async fn branch(&self, _parent: &str, _child: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(&self, _cluster: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn spec_updates_reach_a_load_in_progress() {
        let catalog = Arc::new(StaticCatalog::new());
        catalog.insert(ClusterSpec::new("c1").with_password("old"));
        let gate = Arc::new(tokio::sync::Notify::new());
        let started = Arc::new(tokio::sync::Notify::new());
        let stores = Arc::new(SlowStores { inner: MemoryStores::new(), gate: gate.clone(), started: started.clone() });
        let n = Node::new(catalog.clone(), stores, NodeConfig::default());
        let n2 = n.clone();
        let first = tokio::spawn(async move { n2.handle(req("/", Some(basic("c1", "old")))).await.status });
        let within = Duration::from_secs(30);
        tokio::time::timeout(within, started.notified()).await.expect("the wake reaches the store");
        // The wake read the catalog already; the password changes now.
        catalog.insert(ClusterSpec::new("c1").with_password("new"));
        n.update_spec(ClusterSpec::new("c1").with_password("new"));
        gate.notify_one();
        // The request that started the wake was checked against the old password.
        assert_eq!(tokio::time::timeout(within, first).await.expect("the released wake answers").unwrap(), 200);
        assert_eq!(n.handle(req("/", Some(basic("c1", "old")))).await.status, 401);
        assert_eq!(n.handle(req("/", Some(basic("c1", "new")))).await.status, 200);
        assert!(n.pending_specs.lock().is_empty());
        // Updates of clusters that aren't loaded or loading leave nothing behind.
        n.update_spec(ClusterSpec::new("c2"));
        assert!(n.pending_specs.lock().is_empty());
        // A change that reaches the catalog before the wake finishes (with nobody calling
        // update_spec) is picked up too: the wake reads the catalog again before publishing.
        assert!(n.unload("c1").await);
        let n2 = n.clone();
        let first = tokio::spawn(async move { n2.handle(req("/", Some(basic("c1", "new")))).await.status });
        tokio::time::timeout(within, started.notified()).await.expect("the second wake reaches the store");
        let mut changed = ClusterSpec::new("c1").with_password("newer");
        changed.max_requests_per_second = Some(1000.0);
        catalog.insert(changed);
        gate.notify_one();
        assert_eq!(tokio::time::timeout(within, first).await.expect("the second released wake answers").unwrap(), 200);
        assert_eq!(n.handle(req("/", Some(basic("c1", "new")))).await.status, 401);
        assert_eq!(n.handle(req("/", Some(basic("c1", "newer")))).await.status, 200);
        assert_eq!(n.get_loaded("c1").unwrap().spec().max_requests_per_second, Some(1000.0));
    }

    #[tokio::test]
    async fn request_counts_survive_unloads_and_are_reported_once() {
        let (n, _) = node(NodeConfig { idle_unload: None, ..NodeConfig::default() });
        for _ in 0..3 {
            assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        }
        assert_eq!(n.handle(req("/", Some(basic("c2", "pw2")))).await.status, 200);
        // Refused requests never reach a cluster.
        assert_eq!(n.handle(req("/", Some(basic("c1", "wrong")))).await.status, 401);
        assert_eq!(n.take_request_counts(), vec![("c1".to_string(), 3), ("c2".to_string(), 1)]);
        assert!(n.take_request_counts().is_empty());
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        assert!(n.unload("c1").await);
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        // One request from the unloaded instance, one from the new one.
        assert_eq!(n.take_request_counts(), vec![("c1".to_string(), 2)]);
        assert!(n.take_request_counts().is_empty());
    }

    /// An open scroll keeps its cluster loaded at most `context_pin` past the last request (its
    /// keep-alive is the client's to choose): then the cluster unloads, and the next page finds
    /// no context, as after an Elasticsearch node restart.
    #[tokio::test]
    async fn open_scrolls_pin_their_cluster_up_to_a_cap() {
        let pin = Duration::from_millis(600);
        let (n, _) = node(NodeConfig { idle_unload: Some(Duration::from_millis(40)), context_pin: pin, unload_memory_only: true, ..NodeConfig::default() });
        let send = |method: &str, uri: &str, body: &str| {
            let mut r = EsRequest::json(method, uri, body.to_string());
            r.headers.push(("Authorization".into(), basic("c1", "pw1")));
            let n = n.clone();
            async move { n.handle(r).await }
        };
        assert_eq!(send("PUT", "/i/_doc/1?refresh=true", r#"{"f":1}"#).await.status, 201);
        assert_eq!(send("PUT", "/i/_doc/2?refresh=true", r#"{"f":2}"#).await.status, 201);
        let r = send("GET", "/i/_search?scroll=1h&size=1", "").await;
        assert_eq!(r.status, 200);
        let id = r.body_json().get("_scroll_id").and_then(|v| v.as_str()).unwrap().to_string();
        let opened = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(200)).await;
        if opened.elapsed() < pin {
            assert!(n.get_loaded("c1").is_some(), "an open scroll keeps its cluster loaded for a while");
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while n.get_loaded("c1").is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("c1 unloads once the cap passed, though the scroll's keep-alive is an hour");
        let r = send("POST", "/_search/scroll", &format!(r#"{{"scroll":"1m","scroll_id":"{id}"}}"#)).await;
        assert_eq!(r.status, 404, "{:?}", r.body_json());
        assert!(r.body_json().to_json().contains("search_context_missing_exception"), "{:?}", r.body_json());
    }

    /// A scroll that expires on a cluster kept busy (never idle, never paged again) still gives
    /// its searchers' charge back: the reaper drops expired contexts on every tick.
    #[tokio::test]
    async fn expired_scrolls_are_dropped_on_a_busy_cluster() {
        let (n, _) = node(NodeConfig { idle_unload: Some(Duration::from_millis(400)), unload_memory_only: true, ..NodeConfig::default() });
        let send = |method: &str, uri: &str, body: &str| {
            let mut r = EsRequest::json(method, uri, body.to_string());
            r.headers.push(("Authorization".into(), basic("c1", "pw1")));
            let n = n.clone();
            async move { n.handle(r).await }
        };
        assert_eq!(send("PUT", "/i/_doc/1?refresh=true", r#"{"f":1}"#).await.status, 201);
        assert_eq!(send("GET", "/i/_search?scroll=300ms&size=1", "").await.status, 200);
        let held = |n: &Arc<Node>| n.get_loaded("c1").map(|l| l.cluster.breakers.request_budget().used());
        assert!(held(&n).unwrap() > 0, "the open scroll's searchers are charged");
        let released = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                assert_eq!(send("GET", "/", "").await.status, 200);
                if held(&n) == Some(0) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await;
        assert!(released.is_ok(), "still charged: {:?}", held(&n));
        assert!(n.get_loaded("c1").is_some(), "busy all along");
    }

    #[tokio::test]
    async fn idle_time_starts_when_a_task_ends() {
        let (n, _) = node(NodeConfig { idle_unload: None, ..NodeConfig::default() });
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        let l = n.get_loaded("c1").unwrap();
        // Wide enough that a loaded host's late wake-ups (the gate runs beside builds) can't
        // move a sleep across a boundary: a check fails only after a 150 ms stall.
        let idle = Duration::from_millis(300);
        {
            let _task = l.cluster.tasks.register("indices:data/write/reindex", "long", None, Vec::new());
            tokio::time::sleep(idle * 2).await;
            assert!(n.idle(idle).is_empty(), "a running task pins its cluster");
        }
        // The task ran for longer than the idle timeout: its result still gets a whole timeout.
        assert!(n.idle(idle).is_empty());
        tokio::time::sleep(idle / 2).await;
        assert!(n.idle(idle).is_empty());
        tokio::time::sleep(idle).await;
        assert_eq!(n.idle(idle), vec!["c1".to_string()]);
    }

    #[tokio::test]
    async fn node_and_cluster_ids_are_stable_across_wakes() {
        let (n, _) = node(NodeConfig { idle_unload: None, ..NodeConfig::default() });
        let id = |n: &Arc<Node>, who: (&'static str, &'static str)| {
            let n = n.clone();
            async move {
                let r = n.handle(req("/_nodes/_local?filter_path=nodes.*.name", Some(basic(who.0, who.1)))).await;
                r.body_json().get("nodes").and_then(|v| v.as_object()).and_then(|m| m.keys().next().cloned()).unwrap()
            }
        };
        let uuid = |n: &Arc<Node>| {
            let n = n.clone();
            async move { n.handle(req("/", Some(basic("c1", "pw1")))).await.body_json().get("cluster_uuid").and_then(|v| v.as_str()).unwrap().to_string() }
        };
        let first = id(&n, ("c1", "pw1")).await;
        assert_eq!(first, stable_node_id("c1"));
        assert_eq!(first.len(), 22);
        // A cluster that never wrote anything keeps its uuid too.
        let cluster_uuid = uuid(&n).await;
        assert!(n.unload("c1").await);
        assert_eq!(id(&n, ("c1", "pw1")).await, first);
        assert_eq!(uuid(&n).await, cluster_uuid);
        assert_ne!(id(&n, ("c2", "pw2")).await, first);
    }

    /// Every state a cluster accepted must wake again: a cluster whose saved state fails to load
    /// can never be served. (search-es once took a dense_vector's dims from the first document
    /// without the index_options checks; [`crate::meta_guard`] refuses any such state.)
    #[tokio::test]
    async fn accepted_mappings_always_wake() {
        let (n, _) = node(NodeConfig { idle_unload: None, ..NodeConfig::default() });
        let send = |method: &str, uri: &str, body: &str| {
            let mut r = EsRequest::json(method, uri, body.to_string());
            r.headers.push(("Authorization".into(), basic("c1", "pw1")));
            let n = n.clone();
            async move { n.handle(r).await }
        };
        let mapping = r#"{"mappings":{"properties":{"v":{"type":"dense_vector","index":true,"similarity":"l2_norm","index_options":{"type":"int4_hnsw"}}}}}"#;
        assert_eq!(send("PUT", "/dd", mapping).await.status, 200);
        // Elasticsearch refuses the document (odd dims for int4_hnsw) and keeps the mapping.
        let r = send("POST", "/dd/_doc", r#"{"v":[1,2,3,4,5]}"#).await;
        assert!(r.status >= 400, "{:?}", r.body_json());
        let r = send("GET", "/dd/_mapping", "").await;
        assert!(r.body_json().pointer(&["dd", "mappings", "properties", "v", "dims"]).is_none(), "{:?}", r.body_json());
        // Even dims are fine, and stick.
        assert_eq!(send("POST", "/dd/_doc", r#"{"v":[1,2,3,4]}"#).await.status, 201);
        assert!(n.unload("c1").await);
        let r = send("GET", "/dd/_mapping", "").await;
        assert_eq!(r.status, 200, "{:?}", r.body_json());
        assert_eq!(r.body_json().pointer(&["dd", "mappings", "properties", "v", "dims"]).and_then(|v| v.as_i64()), Some(4));
    }

    #[tokio::test]
    async fn memory_budget_unloads_least_recently_used() {
        let catalog = Arc::new(StaticCatalog::new());
        for c in ["a", "b", "c"] {
            catalog.insert(ClusterSpec::new(c).with_password("pw"));
        }
        let cfg = NodeConfig { idle_unload: None, memory_budget: Some(1), unload_memory_only: true, ..NodeConfig::default() };
        let n = Node::new(catalog, Arc::new(MemoryStores::new()), cfg);
        let write = |c: &str| {
            let mut r = EsRequest::json("PUT", "/i/_doc/1", r#"{"f":"some text"}"#);
            r.headers.push(("Authorization".into(), basic(c, "pw")));
            r
        };
        assert_eq!(n.handle(write("a")).await.status, 201);
        assert!(n.usage("a").await.unwrap().resident_bytes > 1);
        assert_eq!(n.handle(write("b")).await.status, 201);
        // Waking b made room: a (least recently used, idle) went.
        assert_eq!(n.loaded(), vec!["b".to_string()]);
        // A cluster with a request in flight is never evicted.
        let pinned = n.enter(&req("/", Some(basic("b", "pw"))), None).await.unwrap();
        assert_eq!(n.handle(write("c")).await.status, 201);
        let mut loaded = n.loaded();
        loaded.sort();
        assert_eq!(loaded, vec!["b".to_string(), "c".to_string()]);
        drop(pinned);
        // The periodic check: both are over the budget once nothing is in flight.
        let mut evicted = n.enforce_memory(0).await;
        evicted.sort();
        assert_eq!(evicted, vec!["b".to_string(), "c".to_string()]);
        assert!(n.loaded().is_empty());
        // Without a budget nothing is evicted.
        let n = Node::new(Arc::new(StaticCatalog::new()), Arc::new(MemoryStores::new()), NodeConfig { default_cluster: Some("d".into()), ..NodeConfig::default() });
        assert_eq!(n.handle(EsRequest::json("PUT", "/i/_doc/1", r#"{"f":1}"#)).await.status, 201);
        assert!(n.enforce_memory(u64::MAX).await.is_empty());
    }

    #[tokio::test]
    async fn memory_only_documents_are_never_dropped_automatically() {
        // A provider without a data store (a wrapper that didn't forward `data()`): documents
        // live only in memory, so idle and budget unloads must leave such clusters loaded.
        let catalog = Arc::new(StaticCatalog::new());
        for c in ["docs", "empty"] {
            catalog.insert(ClusterSpec::new(c).with_password("pw"));
        }
        let cfg = NodeConfig { idle_unload: Some(Duration::from_millis(30)), memory_budget: Some(1), ..NodeConfig::default() };
        let n = Node::new(catalog, Arc::new(MemoryStores::new()), cfg);
        let send = |c: &str, method: &str, uri: &str, body: &str| {
            let mut r = EsRequest::json(method, uri, body.to_string());
            r.headers.push(("Authorization".into(), basic(c, "pw")));
            let n = n.clone();
            async move { n.handle(r).await.status }
        };
        assert_eq!(send("docs", "PUT", "/i/_doc/1", r#"{"f":1}"#).await, 201);
        assert_eq!(send("empty", "PUT", "/only-metadata", "{}").await, 200);
        // The empty cluster idles out (its metadata is kept); the one with documents stays.
        tokio::time::timeout(Duration::from_secs(5), async {
            while n.get_loaded("empty").is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a cluster without documents unloads");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(n.idle(Duration::ZERO).is_empty());
        assert!(n.enforce_memory(0).await.is_empty());
        assert_eq!(n.loaded(), vec!["docs".to_string()]);
        assert_eq!(send("docs", "GET", "/i/_doc/1", "").await, 200);
        assert_eq!(send("empty", "HEAD", "/only-metadata", "").await, 200);
        // An explicit unload still unloads (the caller decides).
        assert!(n.unload("docs").await);
        assert_eq!(send("docs", "GET", "/i/_doc/1", "").await, 404);
    }

    #[tokio::test]
    async fn a_clusters_own_idle_timeout_applies_without_a_node_default() {
        let catalog = Arc::new(StaticCatalog::new());
        let mut quick = ClusterSpec::new("quick").with_password("pw");
        quick.idle_unload = Some(Duration::from_millis(40));
        catalog.insert(quick);
        catalog.insert(ClusterSpec::new("forever").with_password("pw"));
        let n = Node::new(catalog, Arc::new(MemoryStores::new()), NodeConfig { idle_unload: None, ..NodeConfig::default() });
        for c in ["forever", "quick"] {
            assert_eq!(n.handle(req("/", Some(basic(c, "pw")))).await.status, 200);
        }
        assert!(n.reaper_running(), "a cluster with its own timeout needs the reaper");
        tokio::time::timeout(Duration::from_secs(5), async {
            while n.get_loaded("quick").is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the cluster's own idle timeout unloads it");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(n.loaded(), vec!["forever".to_string()], "no node default: the other stays");
        // A timeout given to a loaded cluster later applies too.
        let mut spec = (*n.get_loaded("forever").unwrap().spec()).clone();
        spec.idle_unload = Some(Duration::from_millis(40));
        n.update_spec(spec);
        assert_eq!(n.handle(req("/", Some(basic("forever", "pw")))).await.status, 200);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !n.loaded().is_empty() || n.reaper_running() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("unloads, then the reaper stops");
    }

    #[tokio::test]
    async fn loaded_clusters_are_admitted_on_the_fast_path() {
        let (n, catalog) = node(NodeConfig::default());
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        // The catalog isn't asked again while the cluster is loaded: removing it changes nothing.
        catalog.remove("c1");
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 200);
        assert_eq!(n.handle(req("/", Some(basic("c1", "wrong")))).await.status, 401);
        assert_eq!(n.wakes.load(Ordering::Relaxed), 1);
        // Once unloaded, it has to be in the catalog to wake.
        assert!(n.unload("c1").await);
        assert_eq!(n.handle(req("/", Some(basic("c1", "pw1")))).await.status, 401);
    }

    struct FailingStores;
    #[async_trait]
    impl StoreProvider for FailingStores {
        async fn meta_store(&self, _cluster: &str) -> anyhow::Result<Arc<dyn search_es::MetaStore>> {
            anyhow::bail!("store unavailable")
        }
        async fn branch(&self, _parent: &str, _child: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(&self, _cluster: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn read_only_posts() {
        let post = |uri: &str| is_read_only_post(&EsRequest::json("POST", uri, Vec::new()));
        for uri in [
            "/_search",
            "/i/_search?q=x",
            "/i,j/_msearch",
            "/_count",
            "/i/_mget",
            "/i/_field_caps?fields=*",
            "/i/_termvectors/1",
            "/_mtermvectors",
            "/i/_explain/1",
            "/i/_validate/query",
            "/_search/scroll",
            "/i/_search/template",
            "/_msearch/template",
            "/i/_rank_eval",
        ] {
            assert!(post(uri), "{uri}");
        }
        for uri in ["/i/_doc", "/i/_bulk", "/i/_update/1", "/i/_delete_by_query", "/i/_update_by_query", "/_reindex", "/i/_refresh", "/i/_flush", "/i/_pit", "/_async_search", "/i/_doc/_search", "/i/_create/_count"] {
            assert!(!post(uri), "{uri}");
        }
        assert!(!is_read_only_post(&EsRequest::json("PUT", "/i/_search", Vec::new())));
    }

    #[tokio::test]
    async fn failed_opens_leave_nothing_behind() {
        let catalog = Arc::new(StaticCatalog::new());
        catalog.insert(ClusterSpec::new("c"));
        let n = Node::new(catalog, Arc::new(FailingStores), NodeConfig { default_cluster: Some("c".into()), ..NodeConfig::default() });
        let r = n.handle(req("/", None)).await;
        assert_eq!(r.status, 503);
        assert!(n.clusters.read().is_empty());
        assert_eq!(n.transition_locks(), 0);
    }

    #[test]
    fn flush_requests() {
        assert!(is_flush(&EsRequest::new("POST", "/_flush")));
        assert!(is_flush(&EsRequest::new("POST", "/a,b/_flush?wait_if_ongoing=true")));
        assert!(is_flush(&EsRequest::new("GET", "/a/_flush/")));
        assert!(!is_flush(&EsRequest::new("PUT", "/_flush")));
        assert!(!is_flush(&EsRequest::new("POST", "/a/_refresh")));
    }
}
