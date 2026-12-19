//! roll search inside rolld: the Elasticsearch REST listener and the `/v1/search` control API.
//!
//! The node keeps segments, the WAL and cluster metadata in the same object storage as the rest
//! of rolld (`--s3-bucket`, or a directory under `--home`); local disk under
//! `<home>/search/cache` is only a cache. Documents are durable: writes are acknowledged once
//! the WAL holds them (local disk, or object storage with `--search-sync-objects`), and a
//! cluster that unloads is flushed first.
//!
//! On a cluster (a roll-cluster backend other than memory) every search cluster is served by the
//! holder of its lease `search:cluster:<name>` (`search_control::cluster`): the catalog is in the
//! system database (`ROLL_SYSTEM_DATABASE`, schema `search`), writes are acknowledged once their
//! WAL batch is in object storage, and this node's REST port runs each request on its cluster's
//! owner. `/v1/search` is served on rolld's API port with every other product's routes, behind
//! its operator gate (auth.rs).

use clap::Args;
use pg_storage::StorageConfig;
use search_control::{Control, SearchConfig};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

/// `--search-request-memory-max`: refused at startup unless it's a byte size, a percentage above
/// 0 and at most 100, or -1.
fn request_memory_max(v: &str) -> Result<String, String> {
    search_control::request_max_limit(v, 1 << 30).map(|_| v.trim().to_string())
}

#[derive(Args, Clone, Debug)]
pub struct SearchArgs {
    /// Disable roll search.
    #[arg(long = "no-search", env = "ROLL_SEARCH_DISABLED", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_disabled: bool,
    /// Run only roll search (`ROLL_PRODUCTS=search`).
    #[arg(long = "search-only", env = "ROLL_SEARCH_ONLY", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_only: bool,
    /// Elasticsearch REST (HTTP/HTTPS) listener.
    #[arg(long = "search-http", env = "ROLL_SEARCH_HTTP", default_value = "127.0.0.1:59200")]
    pub search_http: SocketAddr,
    /// Serve HTTPS with this PEM certificate chain (needs --search-tls-key). The TLS server name
    /// can select the cluster (`<cluster>.<--search-domain>`). A single node only: on a cluster
    /// TLS ends at the edge.
    #[arg(long = "search-tls-cert", env = "ROLL_SEARCH_TLS_CERT", requires = "search_tls_key")]
    pub search_tls_cert: Option<PathBuf>,
    #[arg(long = "search-tls-key", env = "ROLL_SEARCH_TLS_KEY", requires = "search_tls_cert")]
    pub search_tls_key: Option<PathBuf>,
    /// Clusters are reached at `<cluster>.<domain>` (e.g. `search.example.com`): SNI or `Host`
    /// routing, and the host in cluster URLs.
    #[arg(long = "search-domain", env = "ROLL_SEARCH_DOMAIN")]
    pub search_domain: Option<String>,
    /// The URL clients reach clusters at when something sits in front of this node (a load
    /// balancer): cluster URLs use its scheme, host and port.
    #[arg(long = "search-public-url", env = "ROLL_SEARCH_PUBLIC_URL")]
    pub search_public_url: Option<String>,
    /// Unload clusters idle this long, in seconds (a cluster's own idle timeout wins).
    #[arg(long = "search-idle-unload", env = "ROLL_SEARCH_IDLE_UNLOAD", default_value_t = 300)]
    pub search_idle_unload_s: u64,
    /// Cross-cluster replication: how often a follower index looks at its leader while its
    /// looks find something, in milliseconds.
    #[arg(long = "search-follow-poll-ms", env = "ROLL_SEARCH_FOLLOW_POLL_MS", default_value_t = 1000)]
    pub search_follow_poll_ms: u64,
    /// The longest an idle follower index waits between looks, in seconds (the wait doubles
    /// after each look that finds nothing; its first new operation is this late at most).
    #[arg(long = "search-follow-idle-poll", env = "ROLL_SEARCH_FOLLOW_IDLE_POLL", default_value_t = 30)]
    pub search_follow_idle_poll_s: u64,
    /// The most follower indices one cluster may have.
    #[arg(long = "search-follow-max-indices", env = "ROLL_SEARCH_FOLLOW_MAX_INDICES", default_value_t = 64)]
    pub search_follow_max_indices: usize,
    /// Local disk cache for segments, in bytes.
    #[arg(long = "search-cache-bytes", env = "ROLL_SEARCH_CACHE_BYTES", default_value_t = 10 << 30)]
    pub search_cache_bytes: u64,
    /// Memory loaded clusters and their requests may hold together, in MiB (0: no budget for
    /// loaded clusters, and half of the host's memory for both, or of the cgroup's `memory.max`
    /// when lower). Past it in resident memory the least recently used idle clusters unload; a
    /// request (aggregations, ES|QL, kept results) that would take residents and requests past it
    /// fails with `circuit_breaking_exception`.
    #[arg(long = "search-memory-mb", env = "ROLL_SEARCH_MEMORY_MB", default_value_t = 0)]
    pub search_memory_mb: u64,
    /// The most one cluster's `request` circuit breaker may allow, whatever its
    /// `indices.breaker.request.limit`: a byte size (`512mb`) or a percentage of the node's memory
    /// for requests (default `25%`; `-1`: no maximum).
    #[arg(long = "search-request-memory-max", env = "ROLL_SEARCH_REQUEST_MEMORY_MAX", default_value = "25%", value_parser = request_memory_max)]
    pub search_request_memory_max: String,
    /// Memory one Painless script execution may hold, in MiB (0: no limit). Tenants can't
    /// raise it; past it the script fails with a `painless_error`.
    #[arg(long = "search-script-memory-mb", env = "ROLL_SEARCH_SCRIPT_MEMORY_MB", default_value_t = 64)]
    pub search_script_memory_mb: u64,
    /// Request body bytes all clusters together may have in flight on this node, in MiB (0: no
    /// node budget). Each cluster's own budget (twice its `max_body_mb`) is charged to it too;
    /// past it, requests get 429.
    #[arg(long = "search-max-in-flight-body-mb", env = "ROLL_SEARCH_MAX_IN_FLIGHT_BODY_MB", default_value_t = 4096)]
    pub search_max_in_flight_body_mb: u64,
    /// Without ROLL_SECRET_KEY, keep the secrets clients give search clusters (inference keys,
    /// watch passwords, connector secrets, repository credentials) in the clear instead of
    /// refusing them. Local development only.
    #[arg(long = "search-allow-unsealed-secrets", env = "ROLL_SEARCH_ALLOW_UNSEALED_SECRETS", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_allow_unsealed_secrets: bool,
    /// Acknowledge writes once the WAL is in object storage (for nodes with ephemeral disks;
    /// always on in a cluster).
    #[arg(long = "search-sync-objects", env = "ROLL_SEARCH_SYNC_OBJECTS", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_sync_objects: bool,
    /// Keep search data in this directory instead of rolld's object storage (tests).
    #[arg(long = "search-storage-dir", env = "ROLL_SEARCH_STORAGE_DIR")]
    pub search_storage_dir: Option<PathBuf>,
    /// Keep the WAL in this S3 Express One Zone directory bucket (`name--azid--x-s3`): acks in
    /// single-digit milliseconds instead of S3 Standard's tens.
    #[arg(long = "search-wal-bucket", env = "ROLL_SEARCH_WAL_BUCKET")]
    pub search_wal_bucket: Option<String>,
    /// Expect PROXY protocol headers on the REST port (behind an AWS NLB or HAProxy).
    #[arg(long = "search-proxy-protocol", env = "ROLL_SEARCH_PROXY_PROTOCOL", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_proxy_protocol: bool,
    /// The header a trusted proxy in front of the REST port puts the client's address in (e.g.
    /// `CF-Connecting-IP`), for clusters' IP allowlists. Believed only from a peer in
    /// --search-trusted-proxies; never `X-Forwarded-For`, which clients write themselves.
    #[arg(long = "search-client-ip-header", env = "ROLL_SEARCH_CLIENT_IP_HEADER")]
    pub search_client_ip_header: Option<String>,
    /// Comma-separated CIDRs of the proxies whose --search-client-ip-header is believed (the
    /// peer is the PROXY header's source with --search-proxy-protocol).
    #[arg(long = "search-trusted-proxies", env = "ROLL_SEARCH_TRUSTED_PROXIES")]
    pub search_trusted_proxies: Option<String>,
    /// Point-in-time window a cluster has unless it sets its own, in seconds (0: none): how far
    /// back it can be branched or reset.
    #[arg(long = "search-history", env = "ROLL_SEARCH_HISTORY", default_value_t = 86_400)]
    pub search_history_s: u64,
    /// The longest window a cluster may set (`history_s`), in seconds; default and never less
    /// than --search-history. A longer window keeps this node's shared WAL that long too.
    #[arg(long = "search-history-max", env = "ROLL_SEARCH_HISTORY_MAX")]
    pub search_history_max_s: Option<u64>,
    /// Days of daily snapshots the policy every new cluster gets keeps (`cloud-snapshot-policy`
    /// on `found-snapshots`; 0: new clusters get none).
    #[arg(long = "search-backup-days", env = "ROLL_SEARCH_BACKUP_DAYS", default_value_t = 14)]
    pub search_backup_days: u32,
    /// Collect unreferenced segments and WAL files every this many seconds (0: never). In a
    /// cluster, one node at a time runs it.
    #[arg(long = "search-gc-interval", env = "ROLL_SEARCH_GC_INTERVAL", default_value_t = 3600)]
    pub search_gc_interval_s: u64,
    /// Days a deleted cluster's storage is kept, so `POST /v1/search/clusters/{id}/restore`
    /// can bring it back (billed as storage meanwhile); 0 deletes at once.
    #[arg(long = "search-deleted-retention-days", env = "ROLL_SEARCH_DELETED_RETENTION_DAYS", default_value_t = 7)]
    pub search_deleted_retention_days: u64,
    /// The name of every cluster's default snapshot repository, on roll's own object storage
    /// (empty: none).
    #[arg(long = "search-default-repository", env = "ROLL_SEARCH_DEFAULT_REPOSITORY", default_value = "found-snapshots")]
    pub search_default_repository: String,
    /// Let `s3` snapshot repositories reach private addresses (local development with MinIO).
    #[arg(long = "search-repository-allow-private", env = "ROLL_SEARCH_REPOSITORY_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_repository_allow_private: bool,
    /// Let connectors reach databases and buckets at private addresses (local development only:
    /// a tenant could otherwise point one at the node's own network).
    #[arg(long = "search-connectors-allow-private", env = "ROLL_SEARCH_CONNECTORS_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_connectors_allow_private: bool,
    /// Let health alerts' webhooks reach private addresses (local development only: a tenant
    /// could otherwise point one at the node's own network).
    #[arg(long = "search-alerts-allow-private", env = "ROLL_SEARCH_ALERTS_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_alerts_allow_private: bool,
    /// Let clusters' OTLP exports reach private addresses and plain http (local development with
    /// a collector on this machine: a tenant could otherwise point one at the node's own network).
    #[arg(long = "search-exports-allow-private", env = "ROLL_SEARCH_EXPORTS_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_exports_allow_private: bool,
    /// Let inference endpoints reach private addresses (local development with a model server
    /// on this machine, tests).
    #[arg(long = "search-inference-allow-private", env = "ROLL_SEARCH_INFERENCE_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_inference_allow_private: bool,
    /// Let reindex from remote (and the dashboard's migration) reach private addresses (local
    /// development with an Elasticsearch on this machine, tests).
    #[arg(long = "search-reindex-allow-private", env = "ROLL_SEARCH_REINDEX_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_reindex_allow_private: bool,
    /// PEM files of certificate authorities reindex from remote trusts besides the platform's
    /// (Elasticsearch's `reindex.ssl.certificate_authorities`; comma-separated): a remote
    /// cluster with a private CA.
    #[arg(long = "search-reindex-ca", env = "ROLL_SEARCH_REINDEX_CA")]
    pub search_reindex_ca: Option<String>,
    /// How long one reindex from remote task may run before it stops (an Elasticsearch time
    /// value: `24h`, `90m`), so a remote that answers slowly forever can't hold a task.
    #[arg(long = "search-reindex-max-duration", env = "ROLL_SEARCH_REINDEX_MAX_DURATION", default_value = "24h")]
    pub search_reindex_max_duration: String,
    /// Networks no outbound call of roll search reaches, whatever name leads there (CIDRs or
    /// addresses, comma-separated): reindex from remote and migration, connectors, inference
    /// services, watches and snapshot repositories. The fleet's own networks go here; this
    /// node's public addresses are added on their own. `--search-reindex-deny` and
    /// `ROLL_SEARCH_REINDEX_DENY` are its old names.
    #[arg(long = "search-egress-deny", alias = "search-reindex-deny", env = "ROLL_SEARCH_EGRESS_DENY")]
    pub search_egress_deny: Option<String>,
    /// The longest one request that searches may run on this node, in seconds (0: no cap),
    /// counted once for all its shards and phases. A request's own larger `timeout` is lowered
    /// to it; past it a search answers with what it collected, `timed_out: true`
    /// (Elasticsearch has no such cap). Unset: 60 on a daemon that serves
    /// others (ROLL_ADMIN_TOKEN set), none on an open one.
    #[arg(long = "search-max-time", env = "ROLL_SEARCH_MAX_TIME")]
    pub search_max_time_s: Option<u64>,
    /// Search clusters a signed-in person may own, branches included (0: no cap). The operator
    /// and admins aren't capped.
    #[arg(long = "search-max-clusters-per-person", env = "ROLL_SEARCH_MAX_CLUSTERS_PER_PERSON", default_value_t = 50)]
    pub search_max_clusters_per_person: u32,
    /// Of those, clusters that never unload (`idle_timeout_s` 0) a person may own (0: no cap).
    #[arg(long = "search-max-always-on-per-person", env = "ROLL_SEARCH_MAX_ALWAYS_ON_PER_PERSON", default_value_t = 2)]
    pub search_max_always_on_per_person: u32,
    /// Sleeping search clusters this node wakes a minute, one after the other, to seal their
    /// secrets again after a deployment-key rotation (unbilled; only with room in its memory
    /// budget; at least 1; docs/search/architecture.md, "Key rotation").
    #[arg(long = "search-reseal-wakes-per-minute", env = "ROLL_SEARCH_RESEAL_WAKES_PER_MINUTE", default_value_t = 6, value_parser = clap::value_parser!(u32).range(1..))]
    pub search_reseal_wakes_per_minute: u32,
    /// Days each search cluster's security audit log keeps its entries.
    #[arg(long = "search-audit-retention-days", env = "ROLL_SEARCH_AUDIT_RETENTION_DAYS", default_value_t = 7)]
    pub search_audit_retention_days: u64,
    /// MiB of audit entries kept per search cluster (compressed); past it the oldest go.
    #[arg(long = "search-audit-max-mb", env = "ROLL_SEARCH_AUDIT_MAX_MB", default_value_t = 32)]
    pub search_audit_max_mb: u64,
    /// The embedding model behind the `.multilingual-e5-small-elasticsearch` inference endpoint
    /// (and endpoints of the `elasticsearch` service with that model): `e5` runs
    /// multilingual-e5-small on this node's CPUs; `off` answers as Elasticsearch without ML
    /// nodes.
    #[arg(long = "search-embed-model", env = "ROLL_SEARCH_EMBED_MODEL", default_value = "e5", value_parser = ["e5", "off"])]
    pub search_embed_model: String,
    /// Where the model's files are fetched from, once, into `<home>/search/models` (each file at
    /// `<url>/<file>`, checked against the pinned SHA-256 digests). Default: the pinned revision
    /// on Hugging Face.
    #[arg(long = "search-embed-url", env = "ROLL_SEARCH_EMBED_URL")]
    pub search_embed_url: Option<String>,
    /// Read the model's files (`model.safetensors`, `tokenizer.json` of the pinned revision)
    /// from this directory instead of fetching them (air-gapped nodes).
    #[arg(long = "search-embed-dir", env = "ROLL_SEARCH_EMBED_DIR")]
    pub search_embed_dir: Option<PathBuf>,
    /// Embedding worker threads (0: a third of the CPUs, or of --search-embed-cpus).
    #[arg(long = "search-embed-workers", env = "ROLL_SEARCH_EMBED_WORKERS", default_value_t = 0)]
    pub search_embed_workers: usize,
    /// CPUs the embedding workers are pinned to (`0-5,18-23`; empty: not pinned).
    #[arg(long = "search-embed-cpus", env = "ROLL_SEARCH_EMBED_CPUS", default_value = "")]
    pub search_embed_cpus: String,
    /// Drop the model from memory after this many seconds without inputs.
    #[arg(long = "search-embed-idle", env = "ROLL_SEARCH_EMBED_IDLE", default_value_t = 300)]
    pub search_embed_idle_s: u64,
    /// Inputs, and MiB of them, one cluster may have queued for the model; past either a call
    /// gets 429.
    #[arg(long = "search-embed-queue", env = "ROLL_SEARCH_EMBED_QUEUE", default_value_t = 4096)]
    pub search_embed_queue: usize,
    #[arg(long = "search-embed-queue-mb", env = "ROLL_SEARCH_EMBED_QUEUE_MB", default_value_t = 64)]
    pub search_embed_queue_mb: usize,
    /// MiB of inputs every cluster's queues may hold together on the node; past it a call gets
    /// 429.
    #[arg(long = "search-embed-node-queue-mb", env = "ROLL_SEARCH_EMBED_NODE_QUEUE_MB", default_value_t = 512)]
    pub search_embed_node_queue_mb: usize,
    /// Inputs one inference call may carry (each input is cut to the start its 512 tokens come
    /// from, so its length isn't capped).
    #[arg(long = "search-embed-max-inputs", env = "ROLL_SEARCH_EMBED_MAX_INPUTS", default_value_t = 2048)]
    pub search_embed_max_inputs: usize,
    /// Publish Elasticsearch's test cluster features (to run the YAML REST suites against
    /// clusters created through the API). Test deployments only.
    #[arg(long = "search-test-features", env = "ROLL_SEARCH_TEST_FEATURES", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub search_test_features: bool,
}

/// The node's embedding pool from the `--search-embed-*` flags (`None`: the model is off).
fn embed_config(home: &Path, args: &SearchArgs) -> anyhow::Result<Option<search_server::embed::EmbedConfig>> {
    use search_server::embed::{EmbedConfig, ModelSource};
    if args.search_embed_model == "off" {
        return Ok(None);
    }
    let source = match (&args.search_embed_dir, args.search_embed_url.as_deref().filter(|u| !u.is_empty())) {
        (Some(_), Some(_)) => anyhow::bail!("--search-embed-dir and --search-embed-url exclude each other"),
        (Some(d), None) => ModelSource::Dir(d.clone()),
        (None, Some(u)) => ModelSource::Fetch { base: u.trim_end_matches('/').to_string() },
        (None, None) => ModelSource::default_fetch(),
    };
    let mut cfg = EmbedConfig::new(source, home.join("search").join("models"));
    cfg.workers = args.search_embed_workers;
    cfg.cpus = search_server::embed::parse_cpus(&args.search_embed_cpus)?;
    cfg.idle_unload = Duration::from_secs(args.search_embed_idle_s.max(1));
    cfg.queue_inputs = args.search_embed_queue.max(1);
    cfg.max_inputs = args.search_embed_max_inputs.max(1);
    cfg.queue_bytes = args.search_embed_queue_mb.max(1) << 20;
    cfg.node_queue_bytes = args.search_embed_node_queue_mb.max(1) << 20;
    Ok(Some(cfg))
}

/// Health alerts' chat targets (`search_control::alerts`): a channel through one of roll code's
/// chat installs, only one of the rule maker's own roll code owner (the operator's rules, any).
/// Asked again on every send, so a maker who lost the install stops posting through it.
pub struct AlertChat {
    pub accounts: Arc<roll_accounts::Accounts>,
    pub code: Option<Arc<code_control::Code>>,
}

#[async_trait::async_trait]
impl search_control::alerts::AlertChat for AlertChat {
    async fn may_use(&self, made_by: &str, platform: &str, install: &str) -> Result<bool, String> {
        let Some(code) = &self.code else { return Ok(false) };
        let Some((owner, on)) = code.chat_install_owner(install)? else { return Ok(false) };
        if on != platform {
            return Ok(false);
        }
        if made_by == search_control::remotes::OPERATOR {
            return Ok(true);
        }
        // An operator's scoped token, or anything else without a person: no one's install.
        if !made_by.starts_with("usr_") {
            return Ok(false);
        }
        let mine = self.accounts.code_owner_id(made_by).map_err(|e| e.to_string())?;
        Ok(mine.as_deref() == Some(owner.as_str()))
    }

    async fn post(&self, install: &str, channel: &str, text: &str) -> Result<(), String> {
        let code = self.code.as_ref().ok_or_else(|| "roll code isn't running on this server".to_string())?;
        code.post_access_notice(install, channel, text).await
    }
}

pub struct Search {
    pub control: Arc<Control>,
    /// The roll-cluster fleet clusters are served in (`None`: this node alone owns them all).
    cluster: Option<Arc<roll_cluster::Cluster>>,
    listener: tokio::sync::Mutex<Option<tokio::net::TcpListener>>,
    opts: search_server::ListenOptions,
    stop: search_server::Shutdown,
}

/// `--search-max-time` on a daemon that serves others.
const DEFAULT_MAX_TIME_S: u64 = 60;

/// How long a stop may take to flush what's still loaded (a drain has handed the rest over).
const SHUTDOWN: Duration = Duration::from_secs(60);

impl Search {
    /// `cluster`: the node's roll-cluster handle. On a cluster backend other than memory every
    /// cluster is served by the holder of its lease (`search_control::cluster`), with the catalog
    /// in the system database and acknowledgements once writes are in object storage.
    #[allow(clippy::too_many_arguments)]
    /// `open`: the daemon enforces no operator token (one person's own node).
    pub async fn start(home: &Path, args: &SearchArgs, storage: &StorageConfig, public_host: &str, node: &str, cluster: &Arc<roll_cluster::Cluster>, system_database: Option<&str>, db_connections: usize, public: Option<&crate::edge::Public>, keys: Option<&roll_keyring::DeploymentKeys>, open: bool, fleet_names: &[String]) -> anyhow::Result<Self> {
        let mut cfg = SearchConfig::local(home.join("search"));
        let fleet = (cluster.backend_name() != "memory").then(|| cluster.clone());
        cfg.node_name = node.to_string();
        if fleet.is_some() {
            anyhow::ensure!(!matches!(storage, StorageConfig::Local(_)) || args.search_storage_dir.is_some(), "search in a cluster needs S3 (--s3-bucket): the other nodes can't read a local directory");
            let Some(db) = system_database.filter(|u| !u.is_empty()) else {
                anyhow::bail!("search in a cluster needs the system database (ROLL_SYSTEM_DATABASE): every node must see the same catalog");
            };
            cfg.catalog = Some(db.to_string());
            cfg.catalog_connections = db_connections;
            // Another node replays this one's WAL after a takeover.
            cfg.sync_objects = true;
            // WAL objects are named by the node: the cluster's node id is unique per process.
            cfg.node_name = cluster.node_id().to_string();
        }
        cfg.public_host = public_host.to_string();
        cfg.http_port = args.search_http.port();
        cfg.domain = args.search_domain.clone().filter(|d| !d.is_empty());
        cfg.public_url = args.search_public_url.clone().filter(|u| !u.is_empty());
        cfg.idle_unload = Duration::from_secs(args.search_idle_unload_s.max(1));
        cfg.defaults.idle_timeout_s = args.search_idle_unload_s as i64;
        cfg.follow.poll = Duration::from_millis(args.search_follow_poll_ms.max(100));
        cfg.follow.idle_poll = Duration::from_secs(args.search_follow_idle_poll_s.max(1));
        cfg.follow.max_indices = args.search_follow_max_indices;
        cfg.cache_bytes = args.search_cache_bytes;
        cfg.memory_budget = (args.search_memory_mb > 0).then_some(args.search_memory_mb << 20);
        // every cluster's script engine is made after this
        search_painless::set_default_max_execution_bytes(args.search_script_memory_mb << 20);
        cfg.max_in_flight_bytes = (args.search_max_in_flight_body_mb > 0).then(|| usize::try_from(args.search_max_in_flight_body_mb << 20).unwrap_or(usize::MAX));
        cfg.sync_objects |= args.search_sync_objects;
        cfg.history_retention = Duration::from_secs(args.search_history_s);
        cfg.history_max = Duration::from_secs(args.search_history_max_s.unwrap_or(0).max(args.search_history_s));
        cfg.default_backup_days = args.search_backup_days;
        cfg.test_features = args.search_test_features;
        cfg.gc_interval = (args.search_gc_interval_s > 0).then(|| Duration::from_secs(args.search_gc_interval_s));
        cfg.deleted_retention = Duration::from_secs(args.search_deleted_retention_days.saturating_mul(86_400));
        cfg.default_repository = Some(args.search_default_repository.trim().to_string()).filter(|n| !n.is_empty());
        cfg.person_caps = search_control::store::Caps { clusters: args.search_max_clusters_per_person.into(), always_on: args.search_max_always_on_per_person.into() };
        cfg.reseal_wakes_per_minute = args.search_reseal_wakes_per_minute as usize;
        if args.search_connectors_allow_private {
            cfg.node_settings.push((search_control::CONNECTORS_ALLOW_PRIVATE.to_string(), "true".to_string()));
        }
        cfg.alerts_allow_private = args.search_alerts_allow_private;
        cfg.exports_allow_private = args.search_exports_allow_private;
        cfg.audit.retention = Duration::from_secs(args.search_audit_retention_days.max(1) * 86_400);
        cfg.audit.max_bytes = args.search_audit_max_mb.max(1) << 20;
        cfg.node_settings.push((search_control::SEARCH_REQUEST_MAX_LIMIT.to_string(), args.search_request_memory_max.trim().to_string()));
        cfg.embed = embed_config(home, args)?;
        if args.search_repository_allow_private {
            cfg.node_settings.push((search_control::S3_ALLOW_PRIVATE.to_string(), "true".to_string()));
        }
        if args.search_inference_allow_private {
            cfg.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.to_string(), "true".to_string()));
        }
        if args.search_reindex_allow_private {
            cfg.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.to_string(), "true".to_string()));
        }
        if let Some(ca) = args.search_reindex_ca.as_deref().filter(|c| !c.trim().is_empty()) {
            cfg.node_settings.push(("reindex.ssl.certificate_authorities".to_string(), ca.to_string()));
        }
        search_control::check_time_value(&args.search_reindex_max_duration, "--search-reindex-max-duration")?;
        cfg.node_settings.push((search_control::REINDEX_MAX_DURATION.to_string(), args.search_reindex_max_duration.clone()));
        match args.search_max_time_s.unwrap_or(if open { 0 } else { DEFAULT_MAX_TIME_S }) {
            0 => {}
            s => cfg.node_settings.push((search_control::SEARCH_MAX_TIME.to_string(), format!("{s}s"))),
        }
        // Clusters' passwords in the catalog, and the secrets clients give the clusters (watch
        // passwords, connector and Fleet secrets, repository credentials, remotes' API keys),
        // are sealed under the deployment's key. Without one, a single node seals passwords with
        // a key of its own (`<home>/search/key`, search_control::control::node_key), a fleet
        // refuses to start search (every node opens every password), and clients' secrets are
        // refused unless --search-allow-unsealed-secrets.
        cfg.sealer = keys.and_then(search_control::Sealer::from_keys);
        cfg.unsealed_secrets = args.search_allow_unsealed_secrets;
        // Behind the edge, cluster URLs name `<cluster>.search.<region>.<domain>` over HTTPS.
        if let Some(p) = public {
            p.search(&mut cfg);
        }
        // Reindex from remote never reads this node's own endpoints: a tenant's whitelist naming
        // them would read other tenants' clusters through roll (fleet nodes' addresses are
        // private, refused unless private hosts are allowed). The addresses below cover every
        // other outbound call too (search_es::egress).
        let mut blocked = vec![format!("{}:*", public_host.to_ascii_lowercase())];
        if let Some(d) = &cfg.domain {
            blocked.push(format!("{d}:*"));
            blocked.push(format!("*.{d}:*"));
        }
        if let Some(h) = cfg.public_url.as_deref().and_then(|u| reqwest::Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_string)) {
            blocked.push(format!("{h}:*"));
        }
        cfg.node_settings.push(("reindex.remote.blocklist".to_string(), blocked.join(",")));
        // The same endpoints by address, checked on the address a connection uses: a name
        // spelled another way, an IP literal or any DNS name pointing here leads nowhere.
        // Private addresses are refused anyway unless private hosts are allowed (development).
        let given = args.search_egress_deny.clone().or_else(|| std::env::var("ROLL_SEARCH_REINDEX_DENY").ok());
        let mut deny: Vec<String> = given.as_deref().map(|d| d.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        for n in &deny {
            anyhow::ensure!(search_control::egress_deny_net_ok(n), "--search-egress-deny: [{n}] isn't an address or network");
        }
        let mut names: Vec<String> = vec![public_host.to_string()];
        names.extend(cfg.domain.clone());
        // A name under the clusters' wildcard: where `<anything>.<domain>` leads.
        names.extend(cfg.domain.as_deref().map(|d| format!("roll-reindex-probe.{d}")));
        names.extend(cfg.public_url.as_deref().and_then(|u| reqwest::Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_string)));
        // Every product's names (`served_names`), for the web crawler alone: it never fetches
        // roll by any of them, and other outbound calls' deny lists don't grow.
        if !fleet_names.is_empty() {
            cfg.node_settings.push((search_control::CRAWLER_FLEET_NAMES.to_string(), fleet_names.join(",")));
        }
        // Resolved again on every connection (every 30s at most), so the check follows them.
        cfg.node_settings.push((search_control::EGRESS_DENY_NAMES.to_string(), names.join(",")));
        // And their addresses now, for literals (which never reach the resolver).
        for name in names {
            let name = name.trim_start_matches('[').trim_end_matches(']').to_string();
            let addrs: Vec<std::net::IpAddr> = match name.parse::<std::net::IpAddr>() {
                Ok(ip) => vec![ip],
                Err(_) => tokio::net::lookup_host((name.as_str(), 0)).await.map(|a| a.map(|s| s.ip()).collect()).unwrap_or_default(),
            };
            deny.extend(addrs.into_iter().filter(|ip| !roll_net::private_ip(*ip)).map(|ip| ip.to_string()));
        }
        deny.sort();
        deny.dedup();
        if !deny.is_empty() {
            cfg.node_settings.push((search_control::EGRESS_DENY_ADDRESSES.to_string(), deny.join(",")));
        }
        let client = search_server::ClientAddresses::new(args.search_client_ip_header.as_deref(), args.search_trusted_proxies.as_deref())?;
        let mut opts = search_server::ListenOptions { proxy_protocol: args.search_proxy_protocol, client, ..Default::default() };
        if let (Some(c), Some(k)) = (&args.search_tls_cert, &args.search_tls_key) {
            anyhow::ensure!(fleet.is_none(), "--search-tls-cert is for a single node: in a cluster TLS ends at the edge");
            opts.tls = Some(search_server::net::tls_acceptor(&std::fs::read(c)?, &std::fs::read(k)?)?);
        }
        cfg.tls = opts.tls.is_some();
        let wal = match args.search_wal_bucket.as_deref().filter(|b| !b.is_empty()) {
            Some(bucket) => {
                let region = match storage {
                    StorageConfig::S3 { region, .. } => region.clone(),
                    StorageConfig::Local(_) => std::env::var("AWS_REGION").ok(),
                };
                Some(search_store::Objects::new(&StorageConfig::S3 { bucket: bucket.to_string(), region, endpoint: None, prefix: Some("search-wal".into()) })?)
            }
            None => None,
        };
        let objects = match &args.search_storage_dir {
            Some(dir) => search_store::Objects::new(&StorageConfig::Local(dir.clone()))?,
            None => search_store::Objects::new(storage)?,
        };
        let control = Control::open(cfg, objects, wal).await?;
        if let Some(c) = &fleet {
            control.join(c.clone())?;
        }
        let listener = crate::listen::bind(args.search_http).map_err(|e| anyhow::anyhow!("bind {}: {e}", args.search_http))?;
        info!(addr = %args.search_http, tls = control.cfg.tls, domain = ?control.cfg.domain, storage = %control.objects().description, clustered = fleet.is_some(), "search listening");
        Ok(Search { control, cluster: fleet, listener: tokio::sync::Mutex::new(Some(listener)), opts, stop: search_server::Shutdown::new() })
    }

    pub fn router(&self) -> axum::Router {
        search_control::api::router(self.control.clone())
    }

    /// The Elasticsearch REST API for the edge's `<cluster>.search.…` hostnames: each request
    /// runs on its cluster's owner (here on a node alone).
    pub fn rest_router(&self) -> axum::Router {
        search_control::cluster::rest_router(self.control.clone())
    }

    /// The internal route REST requests other nodes forward come in on (their cluster is here).
    pub fn internal(&self, router: axum::Router) -> axum::Router {
        match &self.cluster {
            Some(c) => router.merge(search_control::cluster::internal_router(self.control.clone(), c.clone())),
            None => router,
        }
    }

    /// Serves the REST listener until it fails or [`Search::shutdown`] stops it.
    pub async fn serve(&self) -> anyhow::Result<()> {
        let listener = self.listener.lock().await.take().ok_or_else(|| anyhow::anyhow!("search listener already serving"))?;
        // On a cluster each request runs on its cluster's owner: the front names the cluster,
        // decides the client's address (for IP allowlists) and dispatches it, the address
        // signed (`search_control::cluster`).
        if self.cluster.is_some() {
            let stop = self.stop.clone();
            search_control::cluster::serve_front(listener, self.control.clone(), &self.opts, async move { stop.wait().await }).await?;
            return Ok(());
        }
        search_server::serve_until(listener, self.control.node.clone(), self.opts.clone(), self.stop.clone()).await
    }

    /// Unloads every cluster still loaded here (flushing it and giving its lease back),
    /// accounts usage and makes the WAL durable, then stops the REST listener.
    pub async fn shutdown(&self) {
        if let Err(e) = self.control.shutdown_within(SHUTDOWN).await {
            tracing::warn!(error = %e, "search shutdown");
        }
        self.stop.trigger();
    }
}

/// A new branch takes its parent's workspace home, and goes on that project's canvas: it was made
/// from the project's own cluster, so the project trusts it as it trusts the parent
/// (docs/members.md, "The canvas rule"). A parent with no home leaves the branch without one.
/// A parent that's still a person's own (a home being settled) gives its branch no home: the
/// branch is that person's too, never something the project is handed. A branch that can't be
/// homed there isn't made: the hook's error undoes it (`Control::branched`, 503).
pub fn home_branches(workspace: std::sync::Arc<roll_workspace::Workspace>) -> search_control::control::OnBranch {
    Box::new(move |parent, branch| {
        let kind = roll_workspace::Kind::Search;
        if parent.owner.is_some() {
            return Ok(());
        }
        let home = || -> roll_workspace::Result<()> {
            let Some(project) = workspace.home_of(kind, &parent.id)? else { return Ok(()) };
            workspace.place(roll_workspace::Scope::All, &project, kind, &branch.id, 0.0, 0.0)?;
            workspace.set_home(&roll_workspace::Actor::operator(), &project, kind, &branch.id, true)?;
            // Only there: anything else holding its home would be another project's.
            match workspace.home_of(kind, &branch.id)? {
                Some(p) if p == project => Ok(()),
                other => Err(roll_workspace::Error::Conflict(format!("its home is {other:?}, not {project}"))),
            }
        };
        // Not homed there, the branch isn't made at all (search deletes it): a copy of the
        // project's data never stays its maker's, nor goes in a project a request names.
        blocking(home).map_err(|e| {
            tracing::warn!(branch = branch.name, error = %e, "putting a search branch in its parent's project failed: it's undone");
            e.to_string()
        })
    })
}

/// Where a search cluster is at home in the workspace, for search to check a branch's project.
pub fn home_of(workspace: std::sync::Arc<roll_workspace::Workspace>) -> search_control::control::HomeOf {
    let weak = std::sync::Arc::downgrade(&workspace);
    Box::new(move |id| {
        let Some(ws) = weak.upgrade() else { return Err("the workspace is gone".into()) };
        blocking(|| ws.home_of(roll_workspace::Kind::Search, id)).map_err(|e| e.to_string())
    })
}

/// A quick write to the workspace database from an async hook, on a worker that may block.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Whether this node runs the homes and links passes now: on a fleet, the holder of the
/// singleton lease `search:homes` only; on one node, always.
pub type Leads = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Search clusters and workspace projects (docs/members.md): a cluster at home in a project is the
/// project's, never a person's, and a project still home to clusters isn't deleted from under them.
/// - Canvases and homes keep a cluster by its id (`Owners::canonical`), never a name a later
///   cluster could take.
/// - A cluster homed now (`Homed::Set`: its owner, an admin, the operator, a create's placement,
///   or the same home said again) loses its owner (`Store::disown`: who owned it becomes
///   `made_by`, for their caps), so leaving the project ends their access and a home never stands
///   for a stranger's cluster. A home being settled (the cluster still a person's) moves only with
///   that person or the operator (`Owners::has_person_owner`).
/// - A project's restore brings a kept home back only for a cluster that's the project's, one
///   whose hand-over to it is owed, or one whose owner is an admin or owner there then; decided
///   inside the restore, then settled as what's kept from before is ([`settle_home`]).
/// - A cluster that comes back to life (a failed delete, a restore) after the project it was at
///   home in was deleted keeps no home there (`Workspace::drop_kept_homes`).
/// - What's kept from before is put right at start, before the API listens ([`fix_homes`], then
///   [`fix_links`]), and both again every few minutes ([`passes`]: a hand-over that failed is
///   owed, not forgotten); on a fleet only where `leads` says. Until it's settled, a home whose
///   cluster is still a person's grants the project nothing (`Workspace::trusts`).
/// - Deleting a project at home to live clusters is refused (409), and answered 503 when that
///   can't be read: they'd be no one's.
pub fn members(control: &std::sync::Arc<search_control::Control>, workspace: &std::sync::Arc<roll_workspace::Workspace>) {
    let kind = roll_workspace::Kind::Search;
    // The workspace holds its hooks: they hold it weakly.
    let (c, weak) = (control.clone(), std::sync::Arc::downgrade(workspace));
    workspace.on_homed(Box::new(move |k, r#ref, project, how| {
        if k != kind {
            return;
        }
        // An id only: a ref that's a name (kept from before) is the start-up pass's to settle.
        if !matches!(c.store.id_of(r#ref), Ok(Some(id)) if id == r#ref) {
            tracing::warn!(cluster = r#ref, project, "a search home by a name, not an id: left to the start-up pass");
            return;
        }
        match how {
            // Decided now: recorded as owed first, so a hand-over that fails is done later.
            roll_workspace::Homed::Set => {
                if let Err(e) = c.store.owe_handover(r#ref, project).and_then(|()| c.store.disown(r#ref).map(drop)).and_then(|()| c.store.set_project(r#ref, Some(project)).map(drop)) {
                    tracing::warn!(cluster = r#ref, project, error = %e, "handing a search cluster to its project failed; the homes pass tries again");
                }
            }
            roll_workspace::Homed::Restored => {
                let Some(ws) = weak.upgrade() else { return };
                if let Ok(Some(row)) = ws.home_row(kind, r#ref)
                    && row.project == project
                {
                    settle_home(&c, &ws, &row);
                }
            }
        }
    }));
    // Which kept homes come back with a project's restore, decided inside it.
    let c3 = control.clone();
    workspace.in_restore(Box::new(move |k, r, project| {
        if k != kind {
            return Ok(roll_workspace::HomeBack::Yes);
        }
        let unreadable = |e: anyhow::Error| roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: format!("can't tell whether search cluster {r} comes back with project {project} ({e}): try again") };
        match c3.store.owner_and_made(r).map_err(unreadable)? {
            // The project's own, or no cluster by that id (a name the start-up pass settles).
            None | Some((None, _, _)) => Ok(roll_workspace::HomeBack::Yes),
            Some((Some(owner), _, _)) => match c3.store.owed_handover(r).map_err(unreadable)? {
                Some(p) if p == project => Ok(roll_workspace::HomeBack::Yes),
                _ => Ok(roll_workspace::HomeBack::IfManagedBy(owner)),
            },
        }
    }));
    // A cluster live again after its home project was deleted (it lost the race with the delete's
    // check): that project keeps no home for it.
    let (weak2, c4) = (std::sync::Arc::downgrade(workspace), control.clone());
    control.on_revived(Box::new(move |id| {
        let Some(ws) = weak2.upgrade() else { return };
        match blocking(|| ws.drop_kept_homes(kind, id)) {
            Ok(projects) if !projects.is_empty() => {
                tracing::warn!(cluster = id, ?projects, "a search cluster came back after the project it was at home in was deleted: that project keeps no home for it (it's the operator's now)");
                if let Err(e) = c4.store.set_project(id, None) {
                    tracing::warn!(cluster = id, error = %e, "forgetting a revived search cluster's project failed");
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(cluster = id, error = %e, "dropping a revived search cluster's kept homes failed"),
        }
    }));
    let (c, weak) = (control.clone(), std::sync::Arc::downgrade(workspace));
    // And again inside the delete's transaction: a cluster at home there that came alive since (a
    // restore meanwhile) refuses it.
    let c2 = control.clone();
    workspace.in_delete(Box::new(move |project, homes| {
        for (k, r) in homes {
            if k != kind.as_str() {
                continue;
            }
            match c2.store.id_of(r) {
                Ok(None) => {}
                Ok(Some(_)) => return Err(roll_workspace::Refusal { status: 409, code: "search_clusters".into(), message: format!("project {project} is home to search cluster {r}: delete it first") }),
                Err(e) => return Err(roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: format!("can't tell whether project {project} is home to search clusters ({e}): try again") }),
            }
        }
        Ok(())
    }));
    workspace.before_delete(Box::new(move |d| {
        let Some(ws) = weak.upgrade() else { return Ok(()) };
        let unreadable = |what: String| roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: format!("can't tell whether project {} is home to search clusters ({what}): try again", d.project.name) };
        let homed = ws.homes_in(&d.project.id, kind).map_err(|e| unreadable(e.to_string()))?;
        let mut live = Vec::new();
        for r in homed {
            if c.store.id_of(&r).map_err(|e| unreadable(e.to_string()))?.is_some() {
                live.push(r);
            }
        }
        if live.is_empty() {
            return Ok(());
        }
        Err(roll_workspace::Refusal {
            status: 409,
            code: "search_clusters".into(),
            message: format!("project {} is home to {} search cluster(s) ({}): delete them first", d.project.name, live.len(), live.join(", ")),
        })
    }));
}

/// The homes and links passes again every few minutes, after the ones at start (main.rs), where
/// `leads` says: [`fix_homes`], then [`fix_links`] (both are safe to repeat).
pub fn passes(control: &std::sync::Arc<search_control::Control>, workspace: &std::sync::Arc<roll_workspace::Workspace>, secrets: &std::sync::Arc<roll_secrets::Secrets>, leads: Leads) {
    let (c, weak, sec) = (control.clone(), std::sync::Arc::downgrade(workspace), std::sync::Arc::downgrade(secrets));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(HOMES_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            let (c, Some(ws), Some(sec), leads) = (c.clone(), weak.upgrade(), sec.upgrade(), leads.clone()) else { return };
            let _ = tokio::task::spawn_blocking(move || {
                if leads() {
                    fix_homes(&c, &ws);
                    fix_links(&c, &ws, &sec);
                }
            })
            .await;
        }
    });
}

/// How often the homes and links passes run while the node does ([`fix_homes`], [`fix_links`]).
const HOMES_EVERY: std::time::Duration = std::time::Duration::from_secs(300);

/// A node without roll search: it can't tell a cluster's id from a name (`Owners::canonical`
/// refuses, so nothing places or homes one here) nor whether a project's clusters are live, so a
/// project at home to any is deleted only where search runs (503).
pub fn members_off(workspace: &std::sync::Arc<roll_workspace::Workspace>) {
    let weak = std::sync::Arc::downgrade(workspace);
    workspace.before_delete(Box::new(move |d| {
        let Some(ws) = weak.upgrade() else { return Ok(()) };
        match ws.homes_in(&d.project.id, roll_workspace::Kind::Search) {
            Ok(h) if h.is_empty() => Ok(()),
            _ => Err(roll_workspace::Refusal {
                status: 503,
                code: "unavailable".into(),
                message: format!("project {} may be home to search clusters, which this node can't check: delete it on a node that runs roll search", d.project.name),
            }),
        }
    }));
}

/// One home of a cluster that has an owner, as nobody decided it now (kept from before, back with
/// its project's restore, or a hand-over that failed): handed to the project when its hand-over
/// was decided and is owed (`Store::owe_handover`, recorded when the home was set), or when its
/// owner is an admin or owner there now; otherwise the home goes (someone homed it who doesn't
/// manage the project), unless it was handed over meanwhile. Never decided from timestamps.
pub fn settle_home(c: &search_control::Control, ws: &roll_workspace::Workspace, h: &roll_workspace::HomeRow) {
    let kind = roll_workspace::Kind::Search;
    // The project's already: its tenant is that project (recorded once, for clusters handed over
    // before tenants were).
    let record = || {
        if let Err(e) = c.store.set_project(&h.r#ref, Some(&h.project)) {
            tracing::warn!(cluster = h.r#ref, error = %e, "recording a search cluster's project failed; the homes pass tries again");
        }
    };
    let owner = match c.store.owner_and_made(&h.r#ref) {
        Ok(Some((Some(owner), _, _))) => owner,
        Ok(Some((None, _, _))) => return record(),
        _ => return,
    };
    let owed = matches!(c.store.owed_handover(&h.r#ref), Ok(Some(p)) if p == h.project);
    let manages = matches!(ws.role_in(&h.project, &owner), Ok(Some(roll_auth::roles::Role::Admin | roll_auth::roles::Role::Owner)));
    if owed || manages {
        match c.store.disown(&h.r#ref) {
            Ok(_) => record(),
            Err(e) => tracing::warn!(cluster = h.r#ref, error = %e, "handing a search cluster to its project failed; the homes pass tries again"),
        }
        return;
    }
    // Handed over meanwhile (homed again by its owner or the operator): it stays.
    if !matches!(c.store.owner_and_made(&h.r#ref), Ok(Some((Some(_), _, _)))) {
        return;
    }
    // No hand-over recorded: a home from before members, or one whose record a crash lost between
    // the workspace's commit and search's (it fails closed: the cluster stays its owner's).
    tracing::warn!(cluster = h.r#ref, project = h.project, owner, "a search cluster at home in a project its owner doesn't manage, with no hand-over recorded: its home is dropped and it stays its owner's");
    if let Err(e) = ws.drop_home(kind, &h.r#ref, &h.project).map_err(anyhow::Error::from).and_then(|()| c.store.set_project(&h.r#ref, None).map(drop)) {
        tracing::warn!(cluster = h.r#ref, error = %e, "dropping a search cluster's home failed");
    }
}

/// Puts right what canvases and homes kept of search clusters (live, or with a deleted project for
/// its restore), on every start and then every few minutes; each step is safe to repeat.
/// - A ref that isn't a cluster's id (a name) becomes the id of the cluster that name names, when
///   that cluster existed, and wasn't restored, since before the ref was placed or homed; else (the
///   name was taken since by another cluster, or names none) its places and homes go, kept ones
///   too.
/// - Each home of a cluster with an owner is settled ([`settle_home`]).
pub fn fix_homes(c: &search_control::Control, ws: &roll_workspace::Workspace) {
    let kind = roll_workspace::Kind::Search;
    let mut after = String::new();
    loop {
        let refs = match ws.refs_page(kind, &after, PAGE) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "reading the search clusters canvases keep failed");
                break;
            }
        };
        let last = refs.len() < PAGE as usize;
        for (r#ref, since) in refs {
            after.clone_from(&r#ref);
            // A cluster's id in any state (one being deleted isn't a live name): left as it is.
            if c.store.is_cluster_id(&r#ref).unwrap_or(true) {
                continue;
            }
            match c.store.id_of(&r#ref) {
                Ok(Some(id)) if c.store.owner_and_made(&id).ok().flatten().is_some_and(|(_, made, restored)| made * 1000 <= since && restored.is_none_or(|r| r * 1000 <= since)) => {
                    tracing::warn!(name = r#ref, cluster = id, "a search cluster kept by name on canvases and homes: kept by its id from now on");
                    if let Err(e) = ws.rekey(kind, &r#ref, &id) {
                        tracing::warn!(name = r#ref, error = %e, "keeping a search cluster by its id failed");
                    }
                }
                Ok(_) => {
                    tracing::warn!(name = r#ref, "a search cluster kept by a name that now names another cluster, or none: its places and homes go");
                    if let Err(e) = ws.forget_resource(kind, &r#ref).and_then(|()| ws.forget_kept(kind, &r#ref)) {
                        tracing::warn!(name = r#ref, error = %e, "forgetting a search cluster's places failed");
                    }
                }
                Err(e) => tracing::warn!(name = r#ref, error = %e, "reading a search cluster failed"),
            }
        }
        if last {
            break;
        }
    }
    let mut after = String::new();
    loop {
        let homes = match ws.homes_page(kind, &after, PAGE) {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!(error = %e, "reading search clusters' homes failed");
                break;
            }
        };
        let last = homes.len() < PAGE as usize;
        for h in &homes {
            after.clone_from(&h.r#ref);
            settle_home(c, ws, h);
        }
        if last {
            break;
        }
    }
}

/// How many rows the passes read at once.
const PAGE: i64 = 500;

/// roll secrets' search links that name a cluster by a name (made when the provider still took
/// names, which it now refuses on every read) are kept by the id that name stands for, so running
/// services keep their values: on every start, after [`fix_homes`]. A name is moved to the cluster
/// it names now only when that cluster is on the link's project's canvas and the project trusts it
/// (`Workspace::trusts`, the rule roll secrets' links are written by), and it was made, and last
/// restored, no later than the link was first written as it is now (`Secrets::link_refs`: its
/// earliest version carrying that link, so editing a comment or tags doesn't move it), so it's the
/// one the link was made against.
/// Anything else stays as it is and keeps failing visibly; nothing is dropped.
pub fn fix_links(c: &search_control::Control, ws: &roll_workspace::Workspace, secrets: &roll_secrets::Secrets) {
    let kind = roll_workspace::Kind::Search;
    let links = match secrets.link_refs("search") {
        Ok(l) => l,
        Err(e) => return tracing::warn!(error = %e, "reading roll secrets' search links failed"),
    };
    for (project, name, since) in links {
        let id = match c.store.id_of(&name) {
            Ok(Some(id)) if id != name => id,
            // Kept by its id already, or a name that names nothing now (it stays, and fails).
            Ok(_) => continue,
            Err(e) => {
                tracing::warn!(project, name, error = %e, "reading a search cluster failed");
                continue;
            }
        };
        let on_canvas = ws.projects_of("search", &id).is_ok_and(|p| p.contains(&project));
        let trusted = ws.get(roll_workspace::Scope::All, &project).is_ok_and(|p| ws.trusts(&p, kind, &id));
        let made_before = c.store.owner_and_made(&id).ok().flatten().is_some_and(|(_, made, restored)| made * 1000 <= since && restored.is_none_or(|r| r * 1000 <= since));
        if !(on_canvas && trusted && made_before) {
            // Once per link while the process runs (the pass repeats every few minutes).
            static WARNED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<(String, String)>>> = std::sync::LazyLock::new(Default::default);
            if WARNED.lock().unwrap_or_else(|p| p.into_inner()).insert((project.clone(), name.clone())) {
                tracing::warn!(project, name, cluster = id, "a roll secrets search link by a name that now names a cluster this project doesn't trust, or one made after the link: it stays (and fails) until it's linked by id");
            } else {
                tracing::debug!(project, name, cluster = id, "a roll secrets search link by a name still waits to be linked by id");
            }
            continue;
        }
        match secrets.rekey_links(&project, "search", &name, &id) {
            Ok(n) => tracing::info!(project, name, cluster = id, links = n, "roll secrets search links kept by the cluster's id from now on"),
            Err(e) => tracing::warn!(project, name, error = %e, "keeping roll secrets search links by id failed"),
        }
    }
}

/// roll streams for roll search's `roll_stream` connectors (docs/search/guides/roll-streams.md):
/// streams' own records route on every product's routes (no gate), called in process as roll's own
/// work after roll-access says the connector's maker still reads the stream, on every page
/// (`search_control::streams::Routed`).
pub fn streams_for_search(broker: Arc<stream_broker::Broker>, routes: Arc<std::sync::OnceLock<axum::Router>>, access: Arc<roll_access::Access>) -> search_control::streams::Routed {
    use search_control::streams::Failure;
    let resolve: search_control::streams::ResolveFn = Arc::new(move |stream: &str, topic: &str| {
        let b = &broker;
        let find = || b.find_stream(stream).filter(|s| s.topic(topic).is_some()).map(|s| s.id.clone());
        // On a fleet the topic may be newer than what this node has of the stream.
        find().or_else(|| b.refresh_streams().ok().and_then(|_| find())).ok_or_else(|| match b.find_stream(stream) {
            Some(_) => Failure::Refused(format!("topic {topic} doesn't exist in stream {stream}")),
            None => Failure::Refused(format!("stream {stream} doesn't exist")),
        })
    });
    let gate = access.clone();
    let reaches: search_control::streams::ReachesFn = Arc::new(move |maker: &str, stream: &str| {
        let read = roll_auth::scope::Action::Read;
        match maker.strip_prefix(search_control::alerts::OPERATOR_TOKEN) {
            _ if maker == search_control::remotes::OPERATOR => true,
            Some(grant) => access.grant_reaches(grant, "streams", "stream", stream, read),
            None => access.person_reaches(maker, "streams", "stream", stream, read),
        }
    });
    // At link time, the caller's own read of the topic as the gate would decide it: the token's
    // rules with their project and the policy's agent rules, or the person's session now.
    let may_link: search_control::streams::MayLinkFn = Arc::new(move |acting: String, agent: bool, path: String| {
        let gate = gate.clone();
        Box::pin(async move { gate.acting_may(&acting, agent, "GET", &path, None).await })
    });
    search_control::streams::Routed { routes, resolve, reaches, may_link }
}

/// roll Postgres for roll search's `roll_postgres` connectors (docs/search/architecture.md, "roll
/// Postgres"), on roll Postgres' existing interface only: its catalog (projects, branches, their
/// primary endpoints), its own SQL in process (`SqlAs::Internal`: catalog names only, no trigger of
/// the owner's fires, checked to be the superuser) for the connector's reader role
/// (`search_control::roll_postgres::reader_sql`, a member of roll Postgres' fixed `roll_reader`
/// role and of nothing else), and its connection strings. roll-access says
/// whether the connector's maker may still reveal the database, on every sync
/// (`search_control::roll_postgres::Databases`).
pub struct PostgresForSearch {
    pub control: Arc<pg_control::Control>,
    pub access: Arc<roll_access::Access>,
}

/// How long a reader's new password can start a session (only the handshake checks it): the sync
/// signs in at once, and its login is ended as the sync ends.
const READER_LOGIN_S: i64 = 120;

/// A project by id, or by a name exactly one project has.
fn pick_project(by_id: Option<pg_control::store::Project>, all: impl FnOnce() -> anyhow::Result<Vec<pg_control::store::Project>>, key: &str) -> Result<Option<pg_control::store::Project>, String> {
    if let Some(p) = by_id {
        return Ok(Some(p));
    }
    let mut named = all().map_err(|e| e.to_string())?.into_iter().filter(|p| p.name == key);
    Ok(match (named.next(), named.next()) {
        (Some(p), None) => Some(p),
        _ => None,
    })
}

/// A reader's login from where roll Postgres says its endpoint is (`connection_uri_as`, without the superuser: its proxy,
/// `options=endpoint=<id>` or the endpoint's name under the fleet's domain over TLS), as `role` with
/// `password`. Never logged: the caller holds the password.
async fn login_at(uri: &str, role: &str, password: String) -> Result<search_control::roll_postgres::Login, String> {
    let u = url::Url::parse(uri).map_err(|_| "roll Postgres' connection string doesn't parse".to_string())?;
    let host = u.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
    let port = u.port().unwrap_or(5432);
    let addr = tokio::net::lookup_host((host.as_str(), port)).await.ok().and_then(|mut a| a.next()).ok_or_else(|| format!("roll Postgres' host {host} doesn't resolve"))?;
    let query = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    Ok(search_control::roll_postgres::Login {
        host,
        addr,
        user: role.to_string(),
        password,
        database: u.path().trim_start_matches('/').to_string(),
        options: query("options").unwrap_or_default(),
        tls: query("sslmode").as_deref() == Some("require"),
    })
}

/// What a login runs, as roll's own SQL: [`pg_control::roles::QUIET`] first (its statements
/// neither tracked nor logged, a failed one's text included), then roll Postgres' `roll_reader`
/// kept current ([`pg_control::roles::READER_SQL`]: made if missing, what the owners made since
/// granted to it), then the reader given `verifier` until `until`.
fn login_sql(role: &str, verifier: &str, until: &str) -> (&'static str, String) {
    (pg_control::roles::QUIET, format!("{}{}", pg_control::roles::READER_SQL, search_control::roll_postgres::reader_sql(role, Some((verifier, until)))))
}

impl PostgresForSearch {
    /// The project and the primary endpoint of its branch `branch` (by name or id), when `role` is
    /// one roll makes for a connector.
    fn endpoint(&self, project: &str, branch: &str, role: &str) -> Result<Option<(pg_control::store::Project, pg_control::store::Endpoint)>, String> {
        if !search_control::roll_postgres::valid_role(role) {
            return Err("a role roll doesn't make for a connector".into());
        }
        let c = &self.control;
        let Some(p) = c.store.project(project).map_err(|e| e.to_string())? else { return Ok(None) };
        let Ok(b) = c.branch_in(&p.id, branch) else { return Ok(None) };
        Ok(c.store.endpoint_for_branch(&b.id).map_err(|e| e.to_string())?.map(|ep| (p, ep)))
    }
}

#[async_trait::async_trait]
impl search_control::roll_postgres::Databases for PostgresForSearch {
    async fn resolve(&self, project: &str, branch: &str) -> Result<(String, String), search_control::roll_postgres::Failure> {
        use search_control::roll_postgres::Failure;
        let c = &self.control;
        let by_id = c.store.project(project).map_err(|e| Failure::Unavailable(e.to_string()))?;
        let p = pick_project(by_id, || c.store.projects(), project).map_err(Failure::Unavailable)?.ok_or_else(|| Failure::Refused(format!("roll Postgres has no project {project}")))?;
        let b = c.branch_in(&p.id, branch).map_err(|_| Failure::Refused(format!("roll Postgres project {project} has no branch {branch}")))?;
        Ok((p.id, b.name))
    }

    async fn reaches(&self, maker: &str, project: &str) -> bool {
        let reveal = roll_auth::scope::Action::Reveal;
        let (access, maker, project) = (self.access.clone(), maker.to_string(), project.to_string());
        tokio::task::spawn_blocking(move || match maker.strip_prefix(search_control::alerts::OPERATOR_TOKEN) {
            _ if maker == search_control::remotes::OPERATOR => true,
            Some(grant) => access.grant_reaches(grant, "postgres", "postgres-project", &project, reveal),
            None => access.person_reaches(&maker, "postgres", "postgres-project", &project, reveal),
        })
        .await
        .unwrap_or(false)
    }

    async fn issue(&self, project: &str, branch: &str, role: &str) -> Result<(), String> {
        let (_, ep) = self.endpoint(project, branch, role)?.ok_or("the database's branch is gone")?;
        let sql = format!("{}{}", pg_control::roles::READER_SQL, search_control::roll_postgres::reader_sql(role, None));
        self.control.query(&ep.id, &sql, pg_control::SqlAs::Internal).await.map(drop).map_err(|e| format!("making the connector's role failed: {e}"))
    }

    async fn login(&self, project: &str, branch: &str, role: &str) -> Result<search_control::roll_postgres::Login, String> {
        let (p, ep) = self.endpoint(project, branch, role)?.ok_or("the database's branch is gone")?;
        let password: String = roll_crypto::random_array::<24>().iter().map(|b| format!("{b:02x}")).collect();
        let until = (chrono::Utc::now() + chrono::Duration::seconds(READER_LOGIN_S)).to_rfc3339();
        let verifier = pg_control::roles::scram_verifier(&password);
        let (first, sql) = login_sql(role, &verifier, &until);
        // pg-control's errors carry Postgres' code and message, never its CONTEXT (which quotes the
        // statement); the verifier is scrubbed all the same.
        self.control.query_internal_after(&ep.id, first, &sql).await.map_err(|e| format!("signing the connector's role in failed: {e}").replace(&verifier, "[redacted]"))?;
        // Where the endpoint is, never the superuser's login (`superuser: false`).
        login_at(&self.control.connection_uri_as(&p, &ep.id, false), role, password).await
    }

    async fn close(&self, project: &str, branch: &str, role: &str) -> Result<(), String> {
        let Some((_, ep)) = self.endpoint(project, branch, role)? else { return Ok(()) };
        let sql = search_control::roll_postgres::close_reader_sql(role);
        self.control.query(&ep.id, &sql, pg_control::SqlAs::Internal).await.map(drop).map_err(|e| format!("ending the connector's login failed: {e}"))
    }

    async fn revoke(&self, project: &str, branch: &str, role: &str) -> Result<(), String> {
        // A project or branch that's gone took the role with it.
        let Some((_, ep)) = self.endpoint(project, branch, role)? else { return Ok(()) };
        let sql = search_control::roll_postgres::drop_reader_sql(role);
        self.control.query(&ep.id, &sql, pg_control::SqlAs::Internal).await.map(drop).map_err(|e| format!("dropping the connector's role failed: {e}"))
    }
}

#[cfg(test)]
mod postgres_for_search_tests {
    use super::*;

    fn project(id: &str, name: &str) -> pg_control::store::Project {
        pg_control::store::Project { id: id.into(), name: name.into(), pg_version: 18, region: "local".into(), password: String::new(), created_at: 0, history_retention_s: 0 }
    }

    /// A project by id first; by name only when exactly one project has it.
    #[test]
    fn a_project_is_found_by_id_or_by_a_name_only_one_has() {
        let all = || Ok(vec![project("prj_a", "shop"), project("prj_b", "blog"), project("prj_c", "blog")]);
        assert_eq!(pick_project(Some(project("prj_z", "x")), all, "prj_z").unwrap().map(|p| p.id), Some("prj_z".into()));
        assert_eq!(pick_project(None, all, "shop").unwrap().map(|p| p.id), Some("prj_a".into()));
        assert!(pick_project(None, all, "blog").unwrap().is_none(), "two projects named blog");
        assert!(pick_project(None, all, "nope").unwrap().is_none());
    }

    /// A login goes to the proxy roll Postgres names, with its endpoint option, as the reader with
    /// the password the caller holds; over TLS when the string says so.
    #[tokio::test]
    async fn a_login_goes_where_roll_postgres_says_its_endpoint_is() {
        let l = login_at("postgres://127.0.0.1:6543/main?options=endpoint%3Dep_1&sslmode=disable", "roll_srch_0123456789abcdef", "pw".into()).await.unwrap();
        assert_eq!((l.host.as_str(), l.addr.port(), l.user.as_str(), l.password.as_str(), l.database.as_str(), l.options.as_str(), l.tls), ("127.0.0.1", 6543, "roll_srch_0123456789abcdef", "pw", "main", "endpoint=ep_1", false));
        // The superuser's login in the string (where tenants hold it) is never the reader's.
        let l = login_at("postgres://roll:secret@localhost:5432/main?sslmode=require", "roll_srch_0123456789abcdef", "pw".into()).await.unwrap();
        assert_eq!((l.user.as_str(), l.password.as_str(), l.tls), ("roll_srch_0123456789abcdef", "pw", true));
    }

    /// A login's SQL runs after QUIET (nothing of it tracked or logged), gives the verifier, never
    /// the password, and makes the reader a member of `roll_reader` only, never an owner role or
    /// `pg_read_all_data`.
    #[test]
    fn a_login_is_quiet_and_sends_only_the_verifier() {
        let verifier = pg_control::roles::scram_verifier("the-password");
        let (first, sql) = login_sql("roll_srch_0123456789abcdef", &verifier, "2026-12-18T00:02:00Z");
        assert_eq!(first, pg_control::roles::QUIET);
        assert!(sql.contains(&verifier) && !sql.contains("the-password"));
        assert!(sql.starts_with(pg_control::roles::READER_SQL) && sql.contains("GRANT roll_reader TO roll_srch_0123456789abcdef"), "roll_reader isn't kept first: {sql}");
        assert!(!sql.contains("GRANT pg_read_all_data") && !sql.contains("OWNERS"), "{sql}");
    }
}

/// Forwards roll search's connector state changes (`search_control::Control::connector_events`) to
/// the workspace as `resource.changed` events of the cluster (part `connector`; `count` while it
/// reads, `reason` when it failed). The workspace's database is blocking, so each write runs off the
/// runtime's workers. A receiver that lagged goes on from the newest event: the dashboard reads the
/// cluster's status again anyway, and nothing here is the truth.
pub fn connector_states_to_workspace(mut events: tokio::sync::broadcast::Receiver<search_control::roll_postgres::ConnectorEvent>, ws: Arc<roll_workspace::Workspace>) {
    use tokio::sync::broadcast::error::RecvError;
    tokio::spawn(async move {
        loop {
            let e = match events.recv().await {
                Ok(e) => e,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            let ws = ws.clone();
            let data = connector_change(&e);
            let (cluster, connector) = (e.cluster.clone(), e.connector.clone());
            let told = tokio::task::spawn_blocking(move || ws.resource_changed(roll_workspace::Kind::Search, &cluster, data)).await;
            if let Ok(Err(err)) = told {
                tracing::warn!(cluster = e.cluster, connector, error = %err, "telling the workspace a search connector's state");
            }
        }
    });
}

/// A connector event as the workspace's `resource.changed` data (docs/workspace.md, "Parts of a
/// resource"): never a credential or a row.
fn connector_change(e: &search_control::roll_postgres::ConnectorEvent) -> serde_json::Value {
    let mut data = serde_json::json!({ "part": "connector", "id": e.connector, "state": e.state, "service": e.service });
    if let Some(n) = e.indexed.filter(|_| matches!(e.state, "copying" | "syncing")) {
        data["count"] = n.into();
    }
    if let Some(r) = &e.error {
        data["reason"] = r.clone().into();
    }
    data
}

#[cfg(test)]
mod connector_change_tests {
    use super::*;

    fn event(state: &'static str, indexed: Option<u64>, error: Option<&str>) -> search_control::roll_postgres::ConnectorEvent {
        search_control::roll_postgres::ConnectorEvent {
            kind: "search.connector.state",
            cluster: "srch_1".into(),
            connector: "products".into(),
            service: "roll_postgres",
            state,
            previous: None,
            indexed,
            error: error.map(str::to_string),
            last_synced: None,
            at: 0,
        }
    }

    /// A copy's count while it reads, a failure's reason, and the part named by its id.
    #[test]
    fn a_connector_state_is_the_workspace_part_contract() {
        let copying = connector_change(&event("copying", Some(1200), None));
        assert_eq!(copying, serde_json::json!({ "part": "connector", "id": "products", "state": "copying", "service": "roll_postgres", "count": 1200 }));
        let synced = connector_change(&event("synced", Some(3), None));
        assert!(synced.get("count").is_none() && synced["state"] == "synced", "{synced}");
        let failed = connector_change(&event("failed", None, Some("permission denied for table products")));
        assert_eq!(failed["reason"], "permission denied for table products");
    }
}
