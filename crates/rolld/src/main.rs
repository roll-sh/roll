use clap::Parser;
use pg_control::{Config, Control, api, reconciler};
use pg_proxy::{Proxy, ProxyConfig};
use pg_storage::StorageConfig;
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing::info;

/// mimalloc hands freed memory back to the OS; the system allocator on macOS keeps it.
/// `Counting` keeps each Painless execution's memory account (an add per call on a
/// thread-local counter).
#[global_allocator]
static GLOBAL: search_painless::Counting<mimalloc::MiMalloc> = search_painless::Counting(mimalloc::MiMalloc);

/// `mi_option_purge_delay` (libmimalloc-sys doesn't export the constant).
const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;

mod access;
mod accounts;
mod apps;
mod auth;
mod billing;
mod cluster;
mod code;
mod edge;
mod eval;
mod homes;
mod isolation;
mod last_flush;
mod listen;
#[cfg(test)]
mod local_storage;
mod cache;
mod logs;
mod nosql;
mod notify;
mod intercept;
mod previews;
mod packages;
mod pg_engine;
mod platform;
mod products;
mod queues;
mod storage;
mod databases;
mod redis;
mod region;
mod search;
mod sealed;
mod supervise;
mod storage_events;
mod streams;
mod tasks;
mod secrets;
mod served_names;
mod stay;
mod workspace;
mod zero_bytes;

use products::{Product, Products};

/// roll daemon: serverless Postgres, serverless Redis, S3-compatible storage, Kafka-compatible streams, tasks,
/// RabbitMQ-compatible queues, ScyllaDB/Cassandra-compatible nosql and Elasticsearch-compatible search on your
/// machine (or an EC2 host).
#[derive(Parser)]
#[command(version)]
struct Args {
    /// State directory (SQLite, local data cache, WAL spool).
    #[arg(long, env = "ROLL_HOME", default_value = ".roll")]
    home: PathBuf,
    /// Control-plane HTTP API.
    #[arg(long, env = "ROLL_API", default_value = "127.0.0.1:7070")]
    api: SocketAddr,
    /// Postgres proxy listen address.
    #[arg(long, env = "ROLL_PROXY", default_value = "127.0.0.1:55432")]
    proxy: SocketAddr,
    /// Host written into connection strings.
    #[arg(long, env = "ROLL_PUBLIC_HOST", default_value = "127.0.0.1")]
    public_host: String,
    /// How Postgres computes' fronts reach this daemon's WAL route over TCP (`http://host:port`).
    /// Default: a unix socket under the Postgres home (macOS: host.docker.internal on the API port).
    #[arg(long, env = "ROLL_INTERNAL_URL")]
    internal_url: Option<String>,
    /// What requests' bodies may take of this node's memory, all products' together, in MiB: at least 512. Default: a quarter
    /// of the machine's, or of the container's limit.
    #[arg(long, env = "ROLL_REQUEST_ROOM_MB")]
    request_room_mb: Option<usize>,
    /// Memory per compute unit, in MiB (AWS sizing is 4096).
    #[arg(long, env = "ROLL_MEM_PER_CU", default_value_t = 1024)]
    mem_per_cu: u64,
    /// Endpoint for clients that can't pass `options=endpoint=...`.
    #[arg(long, env = "ROLL_DEFAULT_ENDPOINT")]
    default_endpoint: Option<String>,
    /// S3 bucket for durable storage. Without it, a local directory under --home stands in.
    #[arg(long, env = "ROLL_S3_BUCKET")]
    s3_bucket: Option<String>,
    #[arg(long, env = "ROLL_S3_PREFIX")]
    s3_prefix: Option<String>,
    /// S3-compatible endpoint (MinIO, R2, …). Credentials: AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY
    /// or the instance role.
    #[arg(long, env = "ROLL_S3_ENDPOINT")]
    s3_endpoint: Option<String>,
    #[arg(long, env = "AWS_REGION")]
    s3_region: Option<String>,
    /// Evict suspended branches to object storage after this many seconds.
    #[arg(long, env = "ROLL_EVICT_AFTER", default_value_t = 86_400)]
    evict_after: i64,
    /// Whether the SQL console and `admin` grants' SQL run as a Postgres project's superuser, and
    /// its connection string signs in through the proxy (docs/permissions.md). Default: yes,
    /// except behind the edge (`ROLL_EDGE=1`, roll's hosted fleet), where that SQL runs as the
    /// branch's own role and the proxy refuses the superuser's logins.
    #[arg(long, env = "ROLL_POSTGRES_TENANT_SUPERUSER", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true")]
    postgres_tenant_superuser: Option<bool>,
    /// Run Postgres on roll's own engine (`crates/pg-engine`): a built `roll-engine`'s path, or
    /// `s3://<bucket>` to fetch the build this rolld names (`pg_engine.rs`). Each compute is a
    /// process of this node, with its data in object storage; without it, computes are PostgreSQL
    /// in Docker. A cluster needs it.
    #[arg(long, env = "ROLL_PG_ENGINE")]
    pg_engine: Option<String>,
    /// Postgres is being tried out: to anyone but roll's admins it's a product that's off.
    #[arg(long, env = "ROLL_PG_TRIAL", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true", default_value = "false")]
    pg_trial: bool,
    /// The IPv4 range Postgres projects' networks take a /26 each from (1,024 projects in a /16).
    /// It must be one the host doesn't route (docs/cloud/README.md, "Postgres computes' networks").
    #[arg(long, env = "ROLL_PG_COMPUTE_NETWORKS", default_value = "10.251.0.0/16")]
    pg_compute_networks: pg_control::compute::NetworkPool,
    /// Probe all three Postgres images on startup. Short-lived development nodes can
    /// defer this until the first use of an image.
    #[arg(long, env = "ROLL_PG_LEARN_AT_START", value_parser = clap::builder::BoolishValueParser::new(), action = clap::ArgAction::Set, default_value = "true")]
    pg_learn_at_start: bool,
    /// Postgres' pooled URL: an endpoint named `<id>-pooler` on the proxy's port goes to its
    /// compute's pooler (PgBouncer in roll's compute image, sharing backends between a role's
    /// clients a transaction at a time; docs/postgres/pooled-url.md, "Phase 2b"), and computes on
    /// such an image run one. Off by default: no connection string names it yet.
    #[arg(long, env = "ROLL_PG_POOLER", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true", default_value = "false")]
    pg_pooler: bool,
    /// Redis (RESP) listen address.
    #[arg(long, env = "ROLL_REDIS", default_value = "127.0.0.1:56380")]
    redis: SocketAddr,
    /// Redis REST API (Upstash-compatible) listen address.
    #[arg(long, env = "ROLL_REDIS_HTTP", default_value = "127.0.0.1:58080")]
    redis_http: SocketAddr,
    /// TLS certificate chain and key (PEM) for Redis: clients connect with `rediss://`, and the
    /// TLS server name can select the database.
    #[arg(long, env = "ROLL_REDIS_TLS_CERT", requires = "redis_tls_key")]
    redis_tls_cert: Option<PathBuf>,
    #[arg(long, env = "ROLL_REDIS_TLS_KEY", requires = "redis_tls_cert")]
    redis_tls_key: Option<PathBuf>,
    /// Expect PROXY protocol headers on the Redis port (behind an AWS NLB or HAProxy).
    #[arg(long, env = "ROLL_REDIS_PROXY_PROTOCOL")]
    redis_proxy_protocol: bool,
    /// Let Redis' MIGRATE, REPLICAOF and FAILOVER connect to private addresses in a cluster or
    /// behind the edge too, where they reach public ones only (local development and tests; a node
    /// of its own without the edge always lets them).
    #[arg(long, env = "ROLL_REDIS_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    redis_allow_private: bool,
    /// roll sqlite's data API (libSQL over HTTP) listen address: every database is here, its token
    /// says which.
    #[arg(long, env = "ROLL_SQLITE", default_value = "127.0.0.1:56390")]
    sqlite: SocketAddr,
    /// How much of this node's disk roll sqlite may keep pages of object storage on.
    #[arg(long, env = "ROLL_SQLITE_CACHE_MB", default_value_t = 2_048)]
    sqlite_cache_mb: u64,
    /// roll mysql (MySQL's protocol) listen address.
    #[arg(long, env = "ROLL_MYSQL", default_value = "127.0.0.1:53306")]
    mysql: SocketAddr,
    /// How much of this node's disk roll mysql may keep pieces of object storage on.
    #[arg(long, env = "ROLL_MYSQL_CACHE_MB", default_value_t = 2_048)]
    mysql_cache_mb: u64,
    /// How much of this node's disk all of roll mysql's large transactions may take, all its statements'
    /// sorts and temporary results too, and all its cursors half of it. One of them may take half.
    #[arg(long, env = "ROLL_MYSQL_SCRATCH_MB", default_value_t = 4_096)]
    mysql_scratch_mb: u64,
    /// Where there's no billing: the plan whose limits every account has in roll sqlite and roll mysql, `free` for one, but roll's own.
    /// Without it nothing is limited there. With billing each account has its own plan's.
    #[arg(long, env = "ROLL_DATABASES_PLAN", value_parser = databases::a_plan)]
    databases_plan: Option<String>,
    /// roll sqlite is being tried out: to anyone but roll's admins it's a product that's off.
    #[arg(long, env = "ROLL_SQLITE_TRIAL", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true", default_value = "false")]
    sqlite_trial: bool,
    /// roll mysql is being tried out: the same.
    #[arg(long, env = "ROLL_MYSQL_TRIAL", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true", default_value = "false")]
    mysql_trial: bool,
    /// roll apps is being tried out: the same. What an admin's service serves is everybody's to visit.
    #[arg(long, env = "ROLL_APPS_TRIAL", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true", default_value = "false")]
    apps_trial: bool,
    /// This node's name in object storage (unique per host).
    #[arg(long, env = "ROLL_NODE", default_value = "local")]
    node: String,
    /// Kafka listener for streams.
    #[arg(long, env = "ROLL_KAFKA", default_value = "127.0.0.1:9092")]
    kafka: SocketAddr,
    /// Host and port Kafka clients are told to connect to (default: --public-host and the
    /// listener's port).
    #[arg(long, env = "ROLL_KAFKA_ADVERTISED_HOST")]
    kafka_advertised_host: Option<String>,
    #[arg(long, env = "ROLL_KAFKA_ADVERTISED_PORT")]
    kafka_advertised_port: Option<u16>,
    /// Stream for Kafka connections that don't authenticate; created if missing. Empty to
    /// require SASL on every connection, as it always is behind the edge.
    #[arg(long, env = "ROLL_DEFAULT_STREAM", default_value = "default")]
    default_stream: String,
    /// Serve the Kafka listener over TLS with this PEM certificate chain and key.
    #[arg(long, env = "ROLL_KAFKA_TLS_CERT", requires = "kafka_tls_key")]
    kafka_tls_cert: Option<PathBuf>,
    #[arg(long, env = "ROLL_KAFKA_TLS_KEY", requires = "kafka_tls_cert")]
    kafka_tls_key: Option<PathBuf>,
    /// Require an API key on the HTTP stream data plane (always on with ROLL_ADMIN_TOKEN).
    #[arg(long, env = "ROLL_STREAM_REQUIRE_AUTH")]
    stream_require_auth: bool,
    /// Local disk target for stream data across open partitions, in MiB (0 = only per-topic
    /// `local.retention.*`). Size the volume for this plus a few seconds of ingest.
    #[arg(long, env = "ROLL_STREAM_DISK_MB", default_value_t = 0)]
    stream_disk_mb: u64,
    /// Keep closed partitions' data on local disk instead of serving it from object storage.
    #[arg(long, env = "ROLL_STREAM_KEEP_LOCAL")]
    stream_keep_local: bool,
    /// Run only roll queues (no Postgres control plane or proxy): broker nodes on AWS.
    #[arg(long, env = "ROLL_QUEUES_ONLY", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    queues_only: bool,
    /// Admin token for roll code (`/v1/code`, `/git`); without one the code API is open, like
    /// the rest of the local API.
    #[arg(long, env = "ROLL_CODE_TOKEN")]
    code_token: Option<String>,
    /// Where the API is reachable from outside, for roll code links (default:
    /// http://<public host>:<API port>).
    #[arg(long, env = "ROLL_CODE_PUBLIC_URL")]
    code_public_url: Option<String>,
    /// Base of roll code clone URLs: `<base>/<owner>/<repo>.git`. Default: the web app's address
    /// when rolld knows it (`ROLL_WEB_URL`, or `ROLL_DASHBOARD_ORIGIN`'s first origin), since the
    /// web app serves git there; otherwise <public URL>/git, which every rolld answers.
    #[arg(long, env = "ROLL_CODE_GIT_URL")]
    code_git_url: Option<String>,
    /// Where the web app serves roll code's public pages.
    /// Unset, with `ROLL_DASHBOARD_ORIGIN` set: that origin (its first), never a request's Host.
    #[arg(long, env = "ROLL_WEB_URL", default_value = DEFAULT_WEB_URL)]
    web_url: String,
    /// Bots' trusted turns run in full_access on their own two-user sandbox, asking before no
    /// command until they read outside text (docs/code/bots.md, "Its own sandbox"). Off: no new
    /// turn gets it, and every turn that may still run in it is lowered.
    #[arg(long, env = "ROLL_BOTS_FULL_ACCESS", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true", default_value = "true")]
    bots_full_access: bool,
    /// Let roll code's webhooks and review apps reach loopback and private addresses (local
    /// development only). Unset: allowed only on an open daemon (no ROLL_CODE_TOKEN).
    #[arg(long, env = "ROLL_CODE_WEBHOOK_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true")]
    code_webhook_allow_private: Option<bool>,
    /// Let owners' own reviewer providers (`base_url`) be loopback or private addresses (a
    /// self-hosted model on the operator's network). Unset: only on an open daemon.
    #[arg(long, env = "ROLL_CODE_PROVIDER_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true")]
    code_provider_allow_private: Option<bool>,
    /// Let hosts roll code connects to (a self-managed GitLab's or Gitea's base URL, a plain git
    /// remote) be loopback or private addresses, over plain HTTP too (local development only).
    /// Unset: only on an open daemon.
    #[arg(long, env = "ROLL_CODE_HOSTS_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true")]
    code_hosts_allow_private: Option<bool>,
    /// Where owners' model gateways answer from any computer: `<org>-<four letters>.<host>`
    /// (docs/code/gateway.md, "The public address"), and `roll connect` asks the bare host. Default:
    /// `https://gateway.<edge domain>` behind the edge (`ROLL_EDGE`), else off: a self-hosted rolld
    /// serves the address only when it's set. Empty: off.
    #[arg(long, env = "ROLL_CODE_GATEWAY_URL")]
    code_gateway_url: Option<String>,
    /// roll code previews answer on `<change>.<this domain>` (on the API port).
    #[arg(long, env = "ROLL_CODE_PREVIEW_DOMAIN", default_value = "preview.localhost")]
    code_preview_domain: String,
    /// roll previews' mail catcher: a preview's services send mail here (`SMTP_*`), never to the
    /// people in its data. A port that's taken leaves it off, and previews' mail fails.
    #[arg(long, env = "ROLL_PREVIEWS_SMTP", default_value = "0.0.0.0:2525")]
    previews_smtp: std::net::SocketAddr,
    /// roll previews' egress proxy on the fleet (docs/previews.md, "Roll-only egress on the
    /// fleet"): a closed preview's Fargate task reaches the outside only through it, and only the
    /// hosts its project lists. Unset: off (on Docker each closed preview has a proxy of its own).
    #[arg(long, env = "ROLL_PREVIEWS_EGRESS")]
    previews_egress: Option<std::net::SocketAddr>,
    /// How often (seconds) previews are compared with main's preview (routes from their traces,
    /// errors from their output); unset, every minute for routes and five for errors. Tests set
    /// it low.
    #[arg(long, env = "ROLL_PREVIEWS_COMPARE_EVERY")]
    previews_compare_every: Option<u64>,
    /// The range each preview's own network (its services' when its project limits egress) takes
    /// a /26 from: one the nodes don't route, clear of Postgres' and apps' (docs/previews.md,
    /// "Egress").
    #[arg(long, env = "ROLL_PREVIEWS_NETWORKS", default_value = "10.253.0.0/16")]
    previews_networks: roll_net::subnets::Pool,
    /// Neon's API for previews whose rules take their database from Neon (docs/previews.md, "A
    /// database that isn't roll's"): Neon's own unless set. The operator's, for tests and local
    /// development (a mock of it on a private address is reached then); never a tenant's.
    #[arg(long, env = "ROLL_PREVIEWS_NEON_URL")]
    previews_neon_url: Option<String>,
    /// roll code checks running at once from this node on Fargate (each its own task;
    /// `ROLL_CODE_RUNNER`, see `isolation.rs`). On Docker, checks run in containers packed within
    /// `ROLL_CODE_NODE_CPUS` and `ROLL_CODE_NODE_MEMORY_MB` instead (docs/code/ci.md).
    #[arg(long, env = "ROLL_CODE_RUNNER_CONCURRENCY", default_value_t = 2)]
    code_runner_concurrency: usize,
    /// roll code event streams (`/events`, MCP) one caller may hold open: a token, or an
    /// anonymous client address.
    #[arg(long, env = "ROLL_CODE_MAX_STREAMS_PER_CALLER", default_value_t = 32)]
    code_max_streams_per_caller: usize,
    /// roll code event streams open at once, for everyone.
    #[arg(long, env = "ROLL_CODE_MAX_STREAMS", default_value_t = 10_000)]
    code_max_streams: usize,
    /// Count anonymous roll code event streams by the first X-Forwarded-For address (only behind
    /// a proxy that sets it).
    #[arg(long, env = "ROLL_CODE_TRUST_FORWARDED_FOR", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    code_trust_forwarded_for: bool,
    /// Run only roll code (no Postgres control plane or proxy, Redis, streams, tasks or queues):
    /// the nodes of a roll code cluster.
    #[arg(long, env = "ROLL_CODE_ONLY", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    code_only: bool,
    #[command(flatten)]
    code: code::CodeArgs,
    #[command(flatten)]
    apps: apps::AppsArgs,
    /// S3-compatible storage listen address.
    #[arg(long, env = "ROLL_S3", default_value = "127.0.0.1:59000")]
    s3: SocketAddr,
    /// `<bucket>.<domain>` addresses a bucket (virtual-host style); path style always works.
    #[arg(long, env = "ROLL_S3_DOMAIN")]
    s3_domain: Option<String>,
    /// `<bucket>.<domain>` serves the bucket's static website (S3 website endpoint semantics).
    #[arg(long, env = "ROLL_S3_WEBSITE_DOMAIN")]
    s3_website_domain: Option<String>,
    /// Block public access to every bucket (all four S3 Block Public Access settings, on top of
    /// each bucket's own).
    #[arg(long, env = "ROLL_S3_BLOCK_PUBLIC_ACCESS", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    s3_block_public_access: bool,
    /// Storage class of stored objects (default: INTELLIGENT_TIERING on AWS S3, STANDARD on a
    /// custom endpoint; ignored for a local directory).
    #[arg(long, env = "ROLL_S3_STORAGE_CLASS")]
    s3_storage_class: Option<String>,
    /// Peers in these comma-separated CIDRs are inside roll: their egress is free (default:
    /// loopback and the private ranges).
    #[arg(long, env = "ROLL_S3_INTERNAL_CIDRS")]
    s3_internal_cidrs: Option<String>,
    /// Pass SSE-KMS requests through to the backing bucket (default: on for AWS S3 without a
    /// custom endpoint, off otherwise; a local directory can't).
    #[arg(long, env = "ROLL_S3_KMS")]
    s3_kms: Option<bool>,
    /// Declare that the backing store encrypts every object at rest, so objects without SSE-C or
    /// SSE-KMS are reported as SSE-S3 (`AES256`), as S3 does (default: on for AWS S3 without a
    /// custom endpoint, off otherwise). roll doesn't encrypt them itself: only set it when the
    /// backing store (or the disk under a local directory) really does.
    #[arg(long, env = "ROLL_S3_SSE_S3_AT_REST")]
    s3_sse_s3_at_rest: Option<bool>,
    /// An admin access key to create at startup (local dev and tests), with ROLL_S3_SECRET_KEY.
    #[arg(long, env = "ROLL_S3_ACCESS_KEY", requires = "s3_secret_key")]
    s3_access_key: Option<String>,
    #[arg(long, env = "ROLL_S3_SECRET_KEY", requires = "s3_access_key", hide_env_values = true)]
    s3_secret_key: Option<String>,
    /// Deliver storage event notifications to AWS (SQS, SNS, Lambda, EventBridge) with this
    /// host's AWS credentials. Off, AWS destinations fail validation.
    #[arg(long, env = "ROLL_S3_NOTIFY_AWS", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    s3_notify_aws: bool,
    /// Reach AWS services for storage notifications, Object Lambda and replication checks at
    /// this endpoint instead of AWS (LocalStack, a VPC endpoint).
    #[arg(long, env = "ROLL_S3_NOTIFY_AWS_ENDPOINT")]
    s3_notify_aws_endpoint: Option<String>,
    /// Per-service endpoints, `sqs=<url>,sns=<url>,lambda=<url>,events=<url>` (win over
    /// ROLL_S3_NOTIFY_AWS_ENDPOINT).
    #[arg(long, env = "ROLL_S3_NOTIFY_AWS_ENDPOINTS")]
    s3_notify_aws_endpoints: Option<String>,
    /// Publish storage replication metrics (S3's `ReplicationLatency`, `BytesPendingReplication`,
    /// `OperationsPendingReplication`, `OperationsFailedReplication`) to CloudWatch every minute,
    /// in the `roll/S3` namespace (needs ROLL_S3_NOTIFY_AWS).
    #[arg(long, env = "ROLL_S3_REPLICATION_METRICS_CLOUDWATCH", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    s3_replication_metrics_cloudwatch: bool,
    /// How Object Lambda functions reach the S3 API (`inputS3Url`); default
    /// `http://<public host>:<S3 port>`.
    #[arg(long, env = "ROLL_S3_PUBLIC_ENDPOINT")]
    s3_public_endpoint: Option<String>,
    /// roll storage's developer API (Supabase-Storage-compatible REST, `/storage/v1`) listen
    /// address.
    #[arg(long, env = "ROLL_STORAGE_API", default_value = "127.0.0.1:59001")]
    storage_api: SocketAddr,
    /// The developer API's public URL (`https://storage.example.com/storage/v1`): resumable
    /// upload URLs and the dashboard; default `http://<public host>:<port>/storage/v1`.
    #[arg(long, env = "ROLL_STORAGE_API_PUBLIC_URL")]
    storage_api_public_url: Option<String>,
    /// More endpoints SAML assertions may be for (comma-separated `Recipient`/`Audience`
    /// values), besides `https://signin.aws.amazon.com/saml`.
    #[arg(long, env = "ROLL_S3_SAML_AUDIENCES")]
    s3_saml_audiences: Option<String>,
    /// Let storage webhooks reach loopback and private addresses (single-tenant installs).
    #[arg(long, env = "ROLL_S3_WEBHOOK_ALLOW_PRIVATE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    s3_webhook_allow_private: bool,
    /// Storage's hot-object cache in memory (`256MiB`, `1GiB`; `0` turns the cache off).
    #[arg(long, env = "ROLL_S3_CACHE_MEMORY", default_value = "256MiB")]
    s3_cache_memory: String,
    /// Its disk tier (`10GiB`; `0`: memory only), under ROLL_S3_CACHE_DIR.
    #[arg(long, env = "ROLL_S3_CACHE_DISK", default_value = "10GiB")]
    s3_cache_disk: String,
    /// Where the disk tier lives (default: <home>/storage/cache). Local NVMe is best.
    #[arg(long, env = "ROLL_S3_CACHE_DIR")]
    s3_cache_dir: Option<PathBuf>,
    /// Objects larger than this bypass the cache.
    #[arg(long, env = "ROLL_S3_CACHE_MAX_OBJECT", default_value = "256MiB")]
    s3_cache_max_object: String,
    /// Cache SSE-KMS objects too (S3 would check KMS access on every read; off by default).
    #[arg(long, env = "ROLL_S3_CACHE_KMS", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    s3_cache_kms: bool,
    /// The secret the CDN Worker sends in `X-Roll-CDN-Auth` (set the Worker's
    /// ROLL_CDN_ORIGIN_SECRET to the same). Without it, CDN requests are refused.
    #[arg(long, env = "ROLL_CDN_ORIGIN_SECRET", hide_env_values = true)]
    cdn_origin_secret: Option<String>,
    /// Cloudflare's API, for purges (tests point it at a mock).
    #[arg(long, env = "ROLL_CDN_CLOUDFLARE_API", default_value = "https://api.cloudflare.com/client/v4")]
    cdn_cloudflare_api: String,
    /// Don't run roll storage (the S3 API).
    #[arg(long, env = "ROLL_NO_STORAGE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    no_storage: bool,
    #[command(flatten)]
    queues: queues::QueuesArgs,
    #[command(flatten)]
    tasks: tasks::TasksArgs,
    #[command(flatten)]
    nosql: nosql::NosqlArgs,
    #[command(flatten)]
    edge: edge::EdgeArgs,
    #[command(flatten)]
    streams: streams::StreamArgs,
    #[command(flatten)]
    search: search::SearchArgs,
    #[command(flatten)]
    region: region::RegionArgs,
    /// Products this node runs, comma-separated: postgres, redis, streams, tasks, storage, nosql,
    /// queues, code, apps, search, packages, sqlite, mysql (default: all but sqlite and mysql, which aren't released
    /// yet; packages needs code). `--no-<product>` and `--<product>-only` narrow it.
    #[arg(long, env = "ROLL_PRODUCTS", value_enum, value_delimiter = ',')]
    products: Option<Vec<Product>>,
    /// `text`, or `json`: one JSON object per line, with an access line per HTTP request and
    /// CloudWatch metrics (Embedded Metric Format).
    #[arg(long, env = "ROLL_LOG_FORMAT", value_enum, default_value_t = logs::LogFormat::Text)]
    log_format: logs::LogFormat,
    /// Start sealed: nothing runs until a threshold of the deployment key's shares are posted to
    /// `/v1/secrets/unseal` (`roll secrets unseal`). `<set id>:<threshold>:<key check>`, as `roll
    /// secrets key split` prints it; replaces ROLL_SECRET_KEY (docs/secrets.md, "Starting sealed").
    #[arg(long, env = "ROLL_SECRET_KEY_SEALED")]
    secret_key_sealed: Option<String>,
    /// The deployment key (`secrets::deployment_key`): a sealed start's shares, or the
    /// environment's settings, any wrapped one unwrapped once at startup. In memory only.
    #[arg(skip)]
    deployment_key: Option<roll_keyring::DeploymentKeys>,
    /// Where [`Args::deployment_key`] came from (roll secrets' health says).
    #[arg(skip)]
    key_source: Option<roll_secrets::KeySource>,
    /// Once every listener accepts, write where each one is to this file, as a JSON object of
    /// flag names and addresses (`{"api":"127.0.0.1:41234","s3":…}`; written to a temporary file
    /// and renamed). A listener given port 0 gets a port from the OS: tests start rolld that way
    /// and read the file (`listen.rs`).
    #[arg(long, env = "ROLL_ADDR_FILE")]
    addr_file: Option<PathBuf>,
    /// Try roll secrets on this machine: DIR is the home, made 0700, with a random deployment key
    /// (`secrets.key`) and operator token (`admin.token`) written into it 0600. Runs roll secrets
    /// and access alone, on loopback only, and prints the API's address and an `export` line for
    /// the CLI. Running `rolld --eval DIR` again reuses the same key, token and data; a DIR that
    /// exists, isn't empty and isn't an earlier --eval directory is refused. Takes no
    /// ROLL_PRODUCTS, ROLL_ADMIN_TOKEN, ROLL_SECRET_KEY or --home (docs/secrets/getting-started.md).
    #[arg(long, value_name = "DIR", conflicts_with_all = ["home", "secret_key_sealed"])]
    eval: Option<PathBuf>,
    /// What `--eval` set up (`eval::open`): its directory and operator token.
    #[arg(skip)]
    evaluation: Option<eval::Eval>,
}

impl Args {
    /// The deployment key: what a sealed start's shares gave this node, else what
    /// `ROLL_SECRET_KEY` or a key service's setting gave (unwrapped before any product starts),
    /// with the previous and next keys of a rotation. Every product that seals with it asks here
    /// (never the environment itself), so a wrapped or sealed key reaches them all in memory.
    fn deployment_key(&self) -> Option<&roll_keyring::DeploymentKeys> {
        self.deployment_key.as_ref()
    }

    /// The products this node runs: one set, from `--products` and the older switches.
    /// The system database's connections per product pool on this node
    /// (`ROLL_SYSTEM_DB_CONNECTIONS`, split by [`cluster::DbBudget::split`]).
    fn db_budget(&self) -> anyhow::Result<cluster::DbBudget> {
        Ok(cluster::DbBudget::split(self.code.cluster.system_db_connections, self.products()?))
    }

    fn products(&self) -> anyhow::Result<Products> {
        Products::resolve(products::Switches {
            products: self.products.clone(),
            no_storage: self.no_storage,
            no_queues: self.queues.disabled,
            no_nosql: self.nosql.nosql_disabled,
            no_search: self.search.search_disabled,
            code_only: self.code_only,
            queues_only: self.queues_only,
            nosql_only: self.nosql.nosql_only,
            search_only: self.search.search_only,
            eval: self.eval.is_some(),
        })
    }

    /// The products that only roll's admins have yet (`roll_access::Config::trial`).
    fn trial(&self) -> Products {
        [(self.sqlite_trial, Product::Sqlite), (self.mysql_trial, Product::Mysql), (self.apps_trial, Product::Apps)].into_iter().filter(|(on, _)| *on).map(|(_, p)| p).collect()
    }
}

/// Every socket is a file descriptor: client connections, each product's pools to S3, DynamoDB
/// and Postgres, node-to-node hops. Containers start with a soft limit of 1024, which a fleet node
/// ran out of while draining under the fleet test (`Too many open files`, then nothing could
/// reach the next owner); the hard limit is the real ceiling, so take it, as Go's runtime does.
fn raise_open_files_limit() {
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit and setrlimit only read and write the struct passed.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 && rl.rlim_cur < rl.rlim_max {
            rl.rlim_cur = rl.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
        }
    }
}

fn main() -> anyhow::Result<()> {
    // roll sqlite starts this program again to run a tenant's SQL in: nothing of rolld runs there.
    #[cfg(unix)]
    if sqlite_worker::is_worker() {
        sqlite_worker::worker_main();
    }
    // A FIPS build refuses to start unless aws-lc's FIPS module is in FIPS mode (roll-tls).
    roll_tls::require_fips().map_err(anyhow::Error::msg)?;
    // Return freed memory to the OS right away (mimalloc's default waits 1 s), and have each worker
    // collect its heap when it goes idle: otherwise memory freed after a burst stays with threads
    // that are parked. Measured: no throughput cost; idle footprint after 256 MB of writes 36–56 MB
    // → 24–31 MB (and ~90 MB → ~60 MB with 600 partitions).
    unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, 0) };
    nosql_storage::memory::set_allocator_release(|| unsafe { libmimalloc_sys::mi_collect(true) });
    // Before any product opens SQLite: its allocations aren't counted under one process-wide lock.
    code_sql::uncounted_allocations();
    raise_open_files_limit();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .on_thread_park(|| unsafe { libmimalloc_sys::mi_collect(false) })
        // Memory a thread frees that another (blocking-pool) thread allocated stays with that
        // thread's heap until it allocates in the same size class again or exits. Blocking
        // threads (file reads, block decoding, flushes) mostly don't: with tokio's 10 s
        // keep-alive a compaction left ~3x its working set pinned, and an unload's memory came
        // back only 10 s later. Idle ones exit after 50 ms instead (measured: no slower).
        .thread_keep_alive(std::time::Duration::from_millis(50))
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    // `rolld supervise …`: the fleet's supervisor, which runs rolld (or the dashboard) as its child
    // and swaps it for another build without dropping a connection (supervise.rs).
    if std::env::args_os().nth(1).is_some_and(|a| a == "supervise") {
        std::process::exit(supervise::main(std::env::args_os().skip(1)).await?);
    }
    let args = Args::parse();
    logs::init(args.log_format);
    run_with(args).await
}

/// `ROLL_WEB_URL`'s default, which only a dashboard on this machine's port 3000 answers.
const DEFAULT_WEB_URL: &str = "http://localhost:3000";

/// The dashboard's address when `ROLL_WEB_URL` is left at its default and `ROLL_DASHBOARD_ORIGIN`
/// names where the dashboard is: its first origin. The dashboard's own setting, never a guess
/// from a request's Host (anyone sending a request chooses that).
fn web_url_from_dashboard(web_url: &str, web_url_set: bool, dashboard: Option<&str>) -> Option<String> {
    if web_url_set || web_url != DEFAULT_WEB_URL {
        return None;
    }
    dashboard?.split(',').map(str::trim).find(|o| !o.is_empty()).map(|o| o.trim_end_matches('/').to_string())
}

/// The base of clone URLs when `--code-git-url` isn't given. The web app serves git at
/// `<web>/<owner>/<repo>.git` (the dashboard's routes; the edge on a deployment), so that's the
/// base wherever rolld was told where the web app is. Left at its built-in default, `web_url` is
/// only a guess, and machines clone through this address (agents' grants, `roll preview`): then
/// it's the API's own `/git`, which is there on every rolld.
fn default_git_url(web_url: &str, web_url_set: bool, code_public: &str) -> String {
    if web_url_set || web_url != DEFAULT_WEB_URL { web_url.trim_end_matches('/').to_string() } else { format!("{}/git", code_public.trim_end_matches('/')) }
}

async fn run_with(mut args: Args) -> anyhow::Result<()> {
    // `--eval DIR`: loopback only before any listener is reserved, and nothing written until the
    // rest of the start's settings are known to be fine.
    if args.eval.is_some() {
        eval::check(&args)?;
    }
    // Port-0 listeners get their ports before anything reads the flags (the edge's Kafka move too).
    listen::reserve(&mut args)?;
    if listen::supervised() {
        supervise::own_oom_score(if listen::held() { supervise::OOM_STAGED } else { supervise::OOM_SERVING });
    }
    // `--eval DIR`'s home, key and token, before anything reads them.
    if let Some(dir) = args.eval.clone() {
        eval::open(&mut args, &dir)?;
    }
    // From here on a stop (or the supervisor's handover) is heard, however far the start has got:
    // it runs once the node is up, rather than end the process with the signal's default action.
    let mut signals = StopSignals::listen()?;
    // The supervisor's next build, started held: it takes connections on SIGHUP.
    #[cfg(unix)]
    let mut go = listen::held().then(|| tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())).transpose()?;
    edge::configure(&mut args);
    if let Some(web) = web_url_from_dashboard(&args.web_url, std::env::var_os("ROLL_WEB_URL").is_some_and(|v| !v.is_empty()), std::env::var("ROLL_DASHBOARD_ORIGIN").ok().as_deref()) {
        args.web_url = web;
    }
    // What OAuth's metadata, passkeys, invites and sign-in mails name: said once, so a first run
    // that never set it sees where they point.
    info!(web_url = %args.web_url, "the dashboard's address (ROLL_WEB_URL)");
    let listeners = listen::names(&mut args);
    let mut auth = auth::Auth::new(&args)?;
    // Regions (docs/secrets/multi-region.md): off unless ROLL_REGION is set.
    let regions = region::Settings::resolve(&args.region)?;
    let on = match &regions {
        Some(r) if !r.is_home() => region::read_region_products(args.products.is_some() || args.products()? != Products::released())?,
        _ => args.products()?,
    };
    // A read region's system database is its replica: every product's pool on it is read-only,
    // before any opens.
    if let Some(r) = regions.as_ref().filter(|r| !r.is_home()) {
        let url = args.code.cluster.system_database.as_deref().filter(|u| !u.trim().is_empty());
        let url = url.ok_or_else(|| anyhow::anyhow!("a read region ({}) serves from its replica of the system database: set ROLL_SYSTEM_DATABASE to it", r.me))?;
        code_sql::read_only_server(url)?;
        // A replica that isn't a standby (a copy, or the home's own primary by mistake) serves what
        // the home never wrote, or what it could write and the home never sees.
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            anyhow::ensure!(
                code_sql::in_recovery(url).map_err(|e| anyhow::anyhow!("a read region's system database ({}): {e}", r.me))?,
                "a read region ({}) serves from a physical standby of the home's system database: ROLL_SYSTEM_DATABASE answers pg_is_in_recovery() false",
                r.me
            );
        }
        info!(region = %r.me, home = %r.home, "a read region: roll secrets' metadata from the replica, everything else forwarded to the home");
    }
    // roll packages' owners are roll code's (docs/packages/README.md).
    anyhow::ensure!(!on.on(Product::Packages) || on.on(Product::Code), "ROLL_PRODUCTS names packages without code: roll packages' owners are roll code's; add code, or take packages out");
    let trial = on.both(args.trial());
    info!(products = %on, %trial, "starting");
    cluster::cap_system_db(&args.code, on)?;
    let home = std::path::absolute(&args.home)?;
    // The deployment key is wrapped by one KMS at a time (`ROLL_SECRET_KEY_KMS`, `_GCP_KMS`).
    secrets::check_wrappers()?;
    secrets::check_fake()?;
    // A sealed start: nothing runs until the deployment key's shares unseal this node (sealed.rs).
    let mut api_listener = None;
    if let Some(s) = args.secret_key_sealed.as_deref().filter(|s| !s.trim().is_empty()) {
        let sealed = roll_secrets::unseal::Sealed::parse(s).map_err(anyhow::Error::msg)?;
        let Some((listener, key)) = sealed::unseal(&args, &home, sealed, &listeners, &mut signals).await? else { return Ok(()) };
        args.deployment_key = Some(roll_keyring::DeploymentKeys::new(key, None, None).map_err(anyhow::Error::msg)?);
        args.key_source = Some(roll_secrets::KeySource::Shares);
        api_listener = Some(listener);
    } else if let Some((keys, source)) = secrets::deployment_key().await? {
        // Unwrapped once, here, before any product starts: every product gets the same keys.
        args.deployment_key = Some(keys);
        args.key_source = Some(source);
    }
    let storage_opts = storage::StorageOpts::from(&args);
    let storage = match &args.s3_bucket {
        Some(bucket) => StorageConfig::S3 {
            bucket: bucket.clone(),
            region: args.s3_region.clone(),
            endpoint: args.s3_endpoint.clone(),
            prefix: args.s3_prefix.clone(),
        },
        None => StorageConfig::Local(home.join("objects")),
    };

    // Until it's ready (`announce`, below). (Unsealing it may take people hours, before this.)
    code_sql::starting(true);
    // What requests' bodies take (docs/cloud/README.md, "What requests take of a node"): one room for every product. Beside
    // another process of this node it has half.
    let room = match args.request_room_mb {
        Some(mb) => budget::room::Room::new(mb << 20),
        None => budget::room::Room::of_memory((supervise::total_memory_mb().unwrap_or(16 << 10) as usize) << 20),
    };
    room.halve(listen::held());
    let room_metrics = logs::RoomMetrics::start(&room);
    // Each product on starts here (ROLL_PRODUCTS); one that's off binds nothing and runs nothing.
    let postgres = match on.on(Product::Postgres) {
        true => Some(start_postgres(&args, &home, &storage).await?),
        false => None,
    };
    let mut redis = match on.on(Product::Redis) {
        true => Some(redis::Redis::start(&args, &storage, redis::Redis::clustered(&args)).await?),
        false => None,
    };
    // roll code: same object storage; previews branch roll Postgres and Redis; checks and
    // sandboxes read roll secrets once it's open (below).
    let code_secrets = secrets::ForCode::default();
    // …and get their key for a change's preview from roll previews once it's open (below).
    let check_keys = previews::CheckKeys::default();
    let code = match on.on(Product::Code) {
        true => {
            // They copy only what's at home in a project of the repository's, as the workspace says
            // once it's open (below).
            let data = code_preview::RollData::new(postgres.as_ref().map(|p| p.control.clone()), redis.as_ref().map(|r| r.control.clone()), std::sync::Arc::new(code_secrets.clone()));
            Some(start_code(&args, &room, &auth, &home, &storage, std::sync::Arc::new(data), code_secrets.clone(), check_keys.clone()).await?)
        }
        false => None,
    };
    let cluster = cluster::handle(code.as_ref().map(|c| &*c.code), &args.code, &args.code.default_url(&args.public_host, args.api))?;
    let metrics = logs::ClusterMetrics::start(cluster.clone());
    // roll streams: one owner per stream in a cluster, so it starts once the cluster is joined.
    let mut streams = match on.on(Product::Streams) {
        true => Some(streams::start(&args, &auth, &home, &storage, &cluster).await?),
        false => None,
    };
    // roll tasks on the node's cluster: every node serves it, the cell's leader runs it.
    let tasks = match on.on(Product::Tasks) {
        true => Some(tasks::start(&args.tasks, &auth, &home, &storage, cluster.clone(), tasks::servers(&args, &home)?).await?),
        false => None,
    };
    if let Some(r) = &redis {
        r.join(&cluster);
    }
    if let Some(p) = &postgres {
        p.join(&cluster)?;
    }
    if args.code.cluster.system_database.as_deref().is_some_and(|u| !u.is_empty()) {
        logs::watch_system_database(cluster.node_id().to_string());
    }
    // roll sqlite and roll mysql: one log between them, on the node's cluster.
    let mut databases = databases::Databases::start(&args, &home, &storage, &cluster, on).await?;
    let database_metrics = databases.as_ref().map(|d| logs::DatabaseMetrics::start(cluster.node_id().to_string(), d.signals()));
    // roll nosql: same object storage; in a cluster its databases follow their leases.
    let nosql = match on.on(Product::Nosql) {
        true => Some(nosql::Nosql::start(&home, args.nosql.clone(), &args.public_host, &args.node, &storage, Some(&cluster), args.code.cluster.system_database.as_deref(), args.db_budget()?.nosql, args.code.code_db_ca.as_deref(), edge::Public::of(&args).as_ref()).await?),
        false => None,
    };
    // roll queues on the node's cluster: each queue runs on its lease's holder.
    let queues = match on.on(Product::Queues) {
        true => Some(queues::Queues::start(&home, args.queues.clone(), &args.public_host, cluster.clone(), args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()), &storage, edge::Public::of(&args).as_ref()).await?),
        false => None,
    };

    // roll storage on the node's cluster: every node serves it, the metadata's owner runs it, with
    // its event notifications into roll queues and streams, in process.
    // Its replication targets' roll:// references resolve through roll secrets, set once it's open.
    let storage_secrets = secrets::ForStorage::default();
    let mut storage_svc = match on.on(Product::Storage) {
        true => {
            let sink = std::sync::Arc::new(storage_events::RollSink { queues: queues.as_ref().map(|q| q.broker.clone()), streams: streams.as_ref().map(|s| s.broker.clone()) });
            Some(storage::start(&storage_opts, &home, &storage, cluster.clone(), sink, std::sync::Arc::new(storage_secrets.clone())).await?)
        }
        false => None,
    };

    // roll search: same object storage; the Elasticsearch REST listener and `/v1/search`.
    let search = match on.on(Product::Search) {
        true => Some(search::Search::start(&home, &args.search, &storage, &args.public_host, &args.node, &cluster, args.code.cluster.system_database.as_deref(), args.db_budget()?.search, args.code.code_db_ca.as_deref(), edge::Public::of(&args).as_ref(), args.deployment_key(), !auth.enforcing(), &served_names::fleet_names(&args)).await?),
        false => None,
    };

    // Which product holds how much of the node's memory, by what each counts itself.
    let mut memory = databases.as_ref().map(|d| d.holds()).unwrap_or_default();
    let holds = &mut memory.held;
    let weak = std::sync::Arc::downgrade(&room);
    holds.push(("requests", Box::new(move || Some(weak.upgrade()?.held() as u64))));
    if let Some(r) = &redis {
        let weak = std::sync::Arc::downgrade(&r.control);
        holds.push(("redis", Box::new(move || Some(weak.upgrade()?.node.loaded().iter().map(|d| d.used_memory() as u64).sum()))));
    }
    if let Some(s) = &streams {
        let weak = std::sync::Arc::downgrade(&s.broker);
        holds.push(("streams", Box::new(move || Some(weak.upgrade()?.tail_budget.used() as u64))));
    }
    if let Some(n) = &nosql {
        let weak = std::sync::Arc::downgrade(&n.control);
        holds.push(("nosql", Box::new(move || weak.upgrade().map(|c| { let m = c.storage.memory_stats(); m.memtable_bytes + m.cache_memory_bytes + m.sstable_index_bytes + m.log_pending_bytes }))));
    }
    if let Some(cache) = storage_svc.as_ref().and_then(|s| s.cache.as_ref()) {
        let weak = std::sync::Arc::downgrade(cache);
        holds.push(("storage_cache", Box::new(move || Some(weak.upgrade()?.stats().memory_bytes))));
    }
    if let Some(s) = &search {
        let weak = std::sync::Arc::downgrade(&s.control);
        holds.push(("search", Box::new(move || Some(weak.upgrade()?.node.held_bytes()))));
    }
    logs::watch_memory(cluster.node_id().to_string(), memory);

    // Workspace projects: always on (docs/workspace.md); roll apps places its services there.
    let workspace = workspace::open(&args, &home)?;
    workspace.not_yet(workspace::not_yet(on));
    workspace.trial(workspace::kinds_of(trial));
    // A branch is at home in its parent's workspace project, as search's are.
    if let Some(r) = &redis {
        let follow = databases::branch_follows(workspace.clone(), roll_workspace::Kind::Redis);
        r.control.on_branch(Box::new(move |parent, branch| follow(&parent.id, &branch.id)));
        r.control.copies.halve(listen::held());
        r.control.copies.accounts(databases::accounts(workspace.clone(), roll_workspace::Kind::Redis));
        r.control.places.accounts(databases::accounts(workspace.clone(), roll_workspace::Kind::Redis));
    }
    if let Some(d) = &databases {
        d.at_home_in(&workspace);
    }
    // A Tasks server that's deleted leaves every canvas.
    if let Some(t) = &tasks {
        let ws = workspace.clone();
        t.node.servers().on_deleted(Box::new(move |id| {
            if let Err(e) = ws.forget_resource(roll_workspace::Kind::Tasks, id) {
                tracing::warn!(server = id, error = %e, "taking a deleted Tasks server off its projects failed");
            }
        }));
    }
    // roll apps: services built and run on this host's Docker, each on its lease's holder.
    let apps_secrets = secrets::ForApps::default();
    // The products' routes in process (set once the router is built): roll secrets' links and
    // roll apps' links that issue credentials of their own.
    let products_api = secrets::Api::default();
    let apps = match on.on(Product::Apps) {
        true => Some(
            apps::start(
                &args,
                &home,
                &storage,
                cluster.clone(),
                workspace.clone(),
                code.as_ref().map(|c| c.code.clone()),
                postgres.as_ref().map(|p| p.control.clone()),
                redis.as_ref().map(|r| r.control.clone()),
                apps_secrets.clone(),
                products_api.clone(),
                // apps' search links read and issue as roll secrets' do (`SearchGuard`).
                search.as_ref().map(|s| std::sync::Arc::new(secrets::SearchGuard { workspace: workspace.clone(), search: s.control.clone() })),
                !auth.enforcing(),
                &listeners,
                storage_svc.is_some(),
            )
            .await?,
        ),
        false => None,
    };

    // The internal API: every product's routes, and a clear 404 for the ones that are off.
    let mut router = axum::Router::new();
    if let Some(p) = &postgres {
        // A direct rotation of a branch's role waits for nothing roll apps runs with it.
        let guard = apps::AppRoleGuard { postgres: p.control.clone(), apps: apps.as_ref().map_or_else(|| secrets::AppsAt::Not(cluster.clone()), |a| secrets::AppsAt::Here(a.apps.clone())) };
        router = router.merge(api::router(p.control.clone()).layer(axum::middleware::from_fn_with_state(guard, apps::guard_app_role_rotation)));
    }
    if let Some(r) = &redis {
        router = router.merge(redis_control::api::router(r.control.clone()));
    }
    if let Some(d) = &databases {
        router = router.merge(d.routes());
    }
    if let Some(s) = &streams {
        router = router.merge(stream_broker::http::router(s.broker.clone()));
    }
    if let Some(t) = &tasks {
        router = router.merge(t.api_routes());
    }
    if let Some(c) = &code {
        logs::watch_code_places(cluster.node_id().to_string(), &c.code);
        router = router.merge(code_control::api::router(c.code.clone()));
    }
    if let Some(q) = &queues {
        router = router.merge(q.router());
    }
    if let Some(st) = &storage_svc {
        router = router.merge(st.api_routes());
    }
    if let Some(n) = &nosql {
        router = router.merge(n.router());
    }
    if let Some(s) = &search {
        router = router.merge(s.router());
    }
    if let Some(a) = &apps {
        router = router.merge(a.router());
    }
    // Workspace projects: always on; the operator's, and each signed-in user's own.
    router = router.merge(roll_workspace::router(workspace.clone()));
    // Billing (docs/billing.md): on with Stripe, else its routes answer 503.
    let billing = billing::start(&args, &home, workspace.clone(), cluster.clone())?;
    router = router.merge(billing.router);
    let billing_orgs = billing.orgs;
    let billing = billing.billing;
    if let Some(d) = &databases {
        let plan = args.databases_plan.as_deref().filter(|p| !p.is_empty());
        d.paid_by(&workspace, billing.clone(), plan);
        d.limited_by(&workspace, billing.clone(), &billing_orgs, plan);
    }
    // roll previews: an environment per change of a project's repos (needs roll code).
    let mut previews_engine: Option<std::sync::Arc<roll_previews::Engine>> = None;
    let preview_hosts = match &code {
        Some(c) => {
            let on_products = previews::Products {
                postgres: postgres.as_ref().map(|p| p.control.clone()),
                redis: redis.is_some(),
                nosql: nosql.is_some(),
                storage: storage_svc.is_some(),
                streams: streams.is_some(),
                queues: queues.is_some(),
                tasks: tasks.is_some(),
                routes: products_api.routes(),
            };
            let p = previews::start(&args, &home, c, workspace.clone(), cluster.clone(), on_products, apps.as_ref().map(|a| a.apps.clone()))?;
            router = router.merge(roll_previews::api::router(p.engine.clone()));
            previews_engine = Some(p.engine.clone());
            // roll apps branches an environment's own data as the project's previews say.
            if let Some(a) = &apps {
                let _ = a.previews.set(p.engine.clone());
            }
            check_keys.set(p.engine.store.clone());
            if let Some(internal) = p.internal {
                router = router.merge(internal);
            }
            Some((p.runtime, p.engine))
        }
        None => None,
    };
    // Accounts and sign-in: always on; the gate resolves their session cookies. (Before the
    // evaluator joins the gate: setting sessions makes the gate anew.)
    let accounts = accounts::open(&args, &home, code.as_ref().map(|c| c.code.clone()), !auth.enforcing()).await?;
    let sessions = accounts.sessions();
    auth.sessions(sessions.clone(), &accounts.config().api_url);
    // Billing asks whether an account is an admin's (roll's own, billed nothing).
    billing_orgs.set_accounts(accounts.clone());
    billing::Started::run(&billing);
    // (Once it's known who is roll's own.)
    if let Some(a) = &apps {
        a.apps.set_payers(std::sync::Arc::new(apps::Payers { workspace: workspace.clone(), orgs: billing_orgs.clone(), billing: billing.clone() }));
    }
    // Notifications (docs/notifications.md): what's wrong, told where a person or an org chose.
    let notify = notify::start(&args, &home, workspace.clone(), accounts.clone(), cluster.clone())?;
    router = router.merge(roll_notify::api::router(notify.clone()));
    if let Some(c) = &code {
        c.code.set_notify(notify.clone());
    }
    if let Some(d) = &databases {
        d.mailed_by(&workspace, &accounts, &args.web_url);
    }
    // roll code emails people what their inbox says (their settings choose), through their account.
    if let Some(c) = &code {
        c.code.set_mailbox(std::sync::Arc::new(code::AccountsMail(accounts.clone())));
        c.code.set_addresses(std::sync::Arc::new(code::AccountsAddresses(accounts.clone())));
    }
    // roll apps emails a project's owner what needs them, through their account.
    // The workspace's live feed (docs/workspace.md, "The live feed"): its streams ask roll accounts
    // whether a session still works, and its sequencer, pruning and sweep run on one node.
    workspace.set_sessions(std::sync::Arc::new(workspace::FeedSessions(accounts.clone())));
    {
        let cluster = cluster.clone();
        workspace.run_feed_jobs(std::sync::Arc::new(move || cluster.singleton("workspace:feed")));
    }
    if let Some(a) = &apps {
        let apps_weak = std::sync::Arc::downgrade(&a.apps);
        workspace.probe(roll_workspace::Kind::Service, std::sync::Arc::new(move |s| apps_weak.upgrade().map_or(roll_workspace::Probe::Unknown, |a| a.provisioning_probe(s))));
        a.apps.set_mailbox(std::sync::Arc::new(apps::AccountsMail(accounts.clone())));
        a.apps.set_visitors(std::sync::Arc::new(apps::AccountsVisitors(accounts.clone())));
        // The SSH listener's people: their keys on their accounts.
        a.apps.set_ssh_keys(std::sync::Arc::new(apps::AccountsSsh(accounts.clone())));
        // Visitors a provider vouches for (`access.sso`): roll-accounts signs them in as a
        // visit only, and roll apps lets them in.
        a.apps.set_visitor_sign_in(std::sync::Arc::new(apps::AccountsSignIn(accounts.clone())));
        accounts.set_visit_gate(std::sync::Arc::new(apps::AppsVisitGate(a.apps.clone())));
        // Its waiting deploys and rollouts as cards in Slack or Discord, through roll code's chat
        // ops; a press there acts as the person who pressed.
        if let Some(c) = &code {
            apps::chat(&a.apps, &c.code, &accounts);
            // A repo roll apps deploys for anyone on each push is public to the flow guard
            // (code_control::Code::sends_out); one it can't check counts.
            let apps = a.apps.clone();
            c.code.set_deploys_from(std::sync::Arc::new(move |repo: &str| apps.store.deploys_publicly(repo).unwrap_or_else(|e| Some(format!("roll apps may deploy for anyone (roll couldn't check: {e})")))));
        }
    }
    // roll previews' team access asks the same accounts, and the workspace for who owns what.
    if let Some((_, engine)) = &preview_hosts {
        let _ = engine.visitors.set(std::sync::Arc::new(previews::AccountsVisitors { accounts: accounts.clone(), workspace: workspace.clone() }));
    }
    router = router.merge(roll_accounts::router(accounts.clone()));
    // The products this node runs, as rules name them: MCP lists their tools, the token builder
    // offers them.
    // (The token builder, "who can" and bots leave out what is only tried out.)
    let trial_products: Vec<String> = trial.iter().map(|p| p.name().to_string()).collect();
    let mut mcp_products: Vec<String> = on.without(trial).iter().map(|p| p.name().to_string()).collect();
    if on.on(Product::Code) {
        mcp_products.push("agents".into());
    }
    // roll previews runs with roll code (no switch of its own).
    if preview_hosts.is_some() {
        mcp_products.push("previews".into());
    }
    // roll secrets is always on (no ROLL_PRODUCTS switch): its tools always show.
    mcp_products.push("secrets".into());
    // Scoped tokens, approvals, audit and OAuth (access.rs): the evaluator joins the gate.
    let secrets_envs = access::SecretsEnvs::default();
    let packages_slot = access::PackagesSlot::default();
    auth.count_unknown(&room);
    let access = access::open(
        &args,
        &room,
        &home,
        &auth,
        &mcp_products,
        &trial_products,
        access::Products {
            postgres: postgres.as_ref().map(|p| p.control.clone()),
            redis: redis.as_ref().map(|r| r.control.clone()),
            nosql: nosql.as_ref().map(|n| n.control.clone()),
            databases: databases.as_ref(),
            streams: streams.as_ref().map(|s| s.broker.clone()),
            queues: queues.as_ref().map(|q| q.broker.clone()),
            code: code.as_ref().map(|c| &c.code),
            secrets: secrets_envs.clone(),
            search: search.as_ref().map(|s| s.control.clone()),
            apps: apps.as_ref().map(|a| a.apps.clone()),
            previews: previews_engine.clone(),
            packages: packages_slot.clone(),
            storage: storage_svc.as_ref().map(|s| s.node.clone()),
        },
        workspace.clone(),
    )?;
    // The first to be asked when a project is deleted, before roll secrets.
    if let Some(d) = &databases {
        d.revoke_leaked(&access);
    }
    homes::guard(&workspace, &access, products_api.clone(), on, cluster.clone());
    // People's accounts in the audit log (sign-ins, invites, SSO and SCIM changes).
    accounts.set_audit(std::sync::Arc::new(accounts::AccessAudit(access.clone())));
    // A chat identity linked to an account (roll code's chat ops) takes a session that proved who
    // it is lately, mails the account, and is in the same audit log.
    if let Some(c) = &code {
        c.code.set_chat_accounts(accounts::chat_accounts(sessions.clone(), access.clone()));
    }
    // SSO connections' SCIM tokens found leaked (`rlp_`) stop working, like tokens.
    {
        let accounts = accounts.clone();
        access.on_leaked("rlp_", move |secret, why| accounts.revoke_leaked_scim(secret, why));
    }
    router = router.merge(roll_access::api::router(access.clone()));
    // Users' own tokens act as them, as they are now (docs/permissions.md, "Users' own tokens").
    let _ = access.people.set(sessions);
    // A grant's rate is shared among the nodes serving requests (each enforces its share).
    let nodes = cluster.clone();
    let _ = access.nodes.set(Box::new(move || nodes.nodes().len()));
    // roll secrets: always on (secrets also take their scoped tokens). Its links call the
    // products' routes in process, through the copy taken below: every product's router merges
    // above this line, or its links 404.
    // People's accounts: what a person made acts while they can sign in, and a person's canvas
    // stands only for what's theirs (roll_workspace::Workspace::trusts, asked by every consumer).
    // A deleted account leaves every project through the removal path (docs/members.md): roll
    // accounts' outbox calls this after the deletion's write, and again until it succeeds.
    {
        let ws = workspace.clone();
        accounts.on_deleted(Box::new(move |user| ws.forget_person(user, None).map(|_| ()).map_err(|e| e.to_string())));
        let a = accounts.clone();
        tokio::spawn(async move {
            code_sql::started().await;
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                let a = a.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    a.run_deletions();
                    a.prune_beta();
                    a.run_offboardings();
                })
                .await;
            }
        });
    }
    // Someone disabled, no longer an admin or deleted: roll secrets' hook below, from the outbox.
    let offboarding = accounts.clone();
    // A person who can't sign in any more is `member.deactivated` in each project's events feed.
    {
        let ws = workspace.clone();
        offboarding.on_offboarded("workspace.member_deactivated", Box::new(move |user| ws.person_deactivated(user).map(|_| ()).map_err(|e| e.to_string())));
    }
    // A sponsor who can't sign in any more: every grant they answer for is suspended until an admin
    // names a new sponsor or resumes it (docs/permissions.md, "Sponsors, suspending and access
    // reviews").
    {
        let a = access.clone();
        offboarding.on_offboarded("access.sponsor", Box::new(move |user| a.sponsor_offboarded(user).map(|_| ()).map_err(|e| e.to_string())));
    }
    // A person who can't sign in any more: their own tokens' pending approvals end, each card
    // saying why (docs/permissions.md, "Suspending a grant"); a request one held is refused anyway.
    {
        let a = access.clone();
        offboarding.on_offboarded("access.approvals", Box::new(move |user| a.person_offboarded(user).map(|_| ()).map_err(|e| e.to_string())));
    }
    // What's open is asked about again: whether whoever opened it would still be let in (stay.rs).
    let door = stay::Door::new(&auth, accounts.clone(), access.clone(), code.as_ref().map(|c| c.code.clone()));
    let stays = roll_auth::stay::Stays::new(door.clone(), roll_auth::stay::EVERY);
    auth.set_stays(stays.clone());
    // An admin cutting a person off (docs/permissions.md, "Cutting a person off"): after their
    // tokens and connections, their sessions end (sign out everywhere), unless the call keeps them.
    // What they have open on this node goes with them, on every other within the minute.
    {
        let accounts = accounts.clone();
        access.on_person_revoked("sessions", move |user, _by| {
            let (a, stays) = (accounts.clone(), stays.clone());
            Box::pin(async move {
                let who = user.clone();
                let ended = tokio::task::spawn_blocking(move || match a.revoke_sessions(&user) {
                    Ok(n) => Ok(n),
                    // Nobody by that id signs in: no session to end.
                    Err(roll_accounts::Error::NotFound(_)) => Ok(0),
                    Err(e) => Err(e.to_string()),
                })
                .await
                .map_err(|e| e.to_string())?;
                stays.ask_now(&who);
                ended
            })
        });
    }
    // …and their roll code owner is cut off as a disabled person's is (`Code::suspend_owner`, in
    // its two halves so the answer counts each): its tokens, then its machines' links (each `rlm_`
    // token and its `rlg_` grants; the daemon and its data stay on the person's computer).
    if let Some(code) = code.as_ref().map(|c| c.code.clone()) {
        let owner_of = |accounts: std::sync::Arc<roll_accounts::Accounts>, user: String| async move {
            tokio::task::spawn_blocking(move || accounts.code_owner_id(&user)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
        };
        let (a, c) = (accounts.clone(), code.clone());
        access.on_person_revoked("code_tokens", move |user, _by| {
            let (a, c) = (a.clone(), c.clone());
            Box::pin(async move {
                let Some(owner) = owner_of(a, user).await? else { return Ok(0) };
                tokio::task::spawn_blocking(move || c.end_owner_tokens(&owner)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
            })
        });
        let (a, c) = (accounts.clone(), code.clone());
        access.on_person_revoked("machine_links", move |user, _by| {
            let (a, c) = (a.clone(), c.clone());
            Box::pin(async move {
                let Some(owner) = owner_of(a, user).await? else { return Ok(0) };
                c.end_owner_machines(&owner).await.map_err(|e| e.to_string())
            })
        });
        // …and the chat identities they linked (Slack, Discord) press nothing as them any more
        // (roll apps' Put live and Roll back among them).
        access.on_person_revoked("chat_links", move |user, by| {
            let c = code.clone();
            Box::pin(async move { tokio::task::spawn_blocking(move || c.end_chat_links(&user, &by)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string()) })
        });
    }
    // …their SSH keys go (roll apps' SSH listener signs in with them: a stolen laptop's key would
    // still open a shell in production)…
    {
        let accounts = accounts.clone();
        access.on_person_revoked("ssh_keys", move |user, by| {
            let a = accounts.clone();
            Box::pin(async move { tokio::task::spawn_blocking(move || a.ssh_keys_cut_off(&user, &by)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string()) })
        });
    }
    // …and what they hold open in roll apps ends: shells, commands, tunnels and SSH connections,
    // here at once and on every other node within `cut_off::PASS_S`.
    if let Some(a) = &apps {
        // Every node's pass reads when from roll-access, whichever node took the cut-off.
        struct CutOffs(std::sync::Arc<roll_access::Access>);
        #[async_trait::async_trait]
        impl apps_control::integrations::CutOffs for CutOffs {
            async fn since(&self, since: i64) -> anyhow::Result<Vec<(String, i64)>> {
                let a = self.0.clone();
                tokio::task::spawn_blocking(move || a.store.cut_offs_since(since)).await?.map_err(|e| anyhow::anyhow!("{e}"))
            }
        }
        a.apps.set_cut_offs(std::sync::Arc::new(CutOffs(access.clone())));
        let apps = a.apps.clone();
        access.on_person_revoked("apps_sessions", move |user, _by| {
            let apps = apps.clone();
            Box::pin(async move { apps.cut_off(&user).await.map_err(|e| e.to_string()) })
        });
    }
    // SCIM's groups are the workspace's (docs/members-v1-1.md): a person's grant reads their
    // group roles in the same query as their memberships.
    accounts.set_directory(std::sync::Arc::new(workspace::Directory(workspace.clone())));
    // roll apps binds a reference kept before makers were as the person who set it.
    apps_secrets.set_people(accounts.clone(), access.clone());
    // roll code bots' turns act as their people (crate::platform).
    let platform_accounts = accounts.clone();
    let people = secrets::People { accounts, code: code.as_ref().map(|c| c.code.clone()), search: search.as_ref().map(|s| s.control.clone()), queues: queues.as_ref().map(|q| q.broker.clone()), workspace: std::sync::Arc::downgrade(&workspace), apps: apps.as_ref().map(|a| std::sync::Arc::downgrade(&a.apps)) };
    workspace.set_owners(std::sync::Arc::new(people.clone()));
    // Orgs (docs/orgs.md): each has a roll code owner of its name, and roll code reads what a
    // person reaches of their orgs on every request.
    let accounts = people.accounts.clone();
    workspace.set_txt_lookup(std::sync::Arc::new(move |host| {
        let accounts = accounts.clone();
        Box::pin(async move { accounts.txt(&host).await })
    }));
    workspace.set_org_owners(std::sync::Arc::new(workspace::OrgOwners { code: code.as_ref().map(|c| c.code.clone()), accounts: people.accounts.clone(), packages: packages_slot.clone() }));
    if let Some(b) = &billing {
        workspace.set_org_use(std::sync::Arc::new(workspace::OrgUse { code: code.as_ref().map(|c| c.code.clone()), packages: packages_slot.clone(), billing: b.clone(), notify: notify.clone() }));
        // (A read region's replica writes nothing.)
        if !region::read_region(&args.region) {
            workspace::sweep_unused_orgs(workspace.clone(), cluster.clone());
        }
        workspace.set_affiliate_rules(std::sync::Arc::new(billing::AffiliateRules(b.clone())));
        // Who pays for an org changed: its machines are held to that one's plan and spend cap now,
        // not at billing's next pass.
        let (b, on) = (b.clone(), tokio::runtime::Handle::current());
        workspace.on_event(Box::new(move |e| {
            if e.action.starts_with("org.affiliate") && e.detail["as"] == "parent" {
                let (b, org) = (b.clone(), e.project.clone());
                on.spawn(async move { b.sync_account(&org, false).await });
            }
            Ok(())
        }));
    }
    if let Some(c) = &code {
        c.code.set_org_reach(std::sync::Arc::new(workspace::OrgReach { workspace: workspace.clone(), accounts: people.accounts.clone() }));
        // A repo's import shows on every canvas it's on as it goes (docs/workspace.md,
        // "Provisioning"): the workspace keeps it and tells the live feed.
        let ws = workspace.clone();
        c.code.on_provisioning(std::sync::Arc::new(move |repo, state, error| {
            let state = match state {
                "creating" => roll_workspace::Provisioning::Creating,
                "ready" => roll_workspace::Provisioning::Ready,
                _ => roll_workspace::Provisioning::Failed,
            };
            let go = || {
                if let Err(e) = ws.provisioning(roll_workspace::Kind::Repo, repo, state, error) {
                    tracing::warn!(repo, error = %e, "telling the workspace a repo's import");
                }
            };
            // The workspace's database is blocking: off the runtime's worker where there is one.
            steps::aside(go);
        }));
        // A repo left `creating` (its tell lost) is asked about by the workspace's sweep.
        let code_weak = std::sync::Arc::downgrade(&c.code);
        workspace.probe(roll_workspace::Kind::Repo, std::sync::Arc::new(move |r| code_weak.upgrade().map_or(roll_workspace::Probe::Unknown, |c| c.import_probe(r))));
        // A person's profile secrets (docs/code/bots.md §7.9): their own project, made on first use.
        c.code.set_profile_secrets(std::sync::Arc::new(secrets::ProfileFor { secrets: code_secrets.clone(), accounts: people.accounts.clone() }));
        // Sandboxes on roll's machines bill their project's namespace, else their owner's
        // (docs/billing.md), held to its plan by roll billing when it's on; a project that moved
        // into an org moves its sandboxes' machines to the org's account at once.
        c.code.set_sandbox_billing(std::sync::Arc::new(workspace::SandboxNamespaces { workspace: workspace.clone(), accounts: people.accounts.clone(), orgs: billing_orgs.clone() }), billing.clone());
        // What roll CI's runs come to, a repo's time in ten-minute blocks (docs/billing.md, "CI prices").
        if let Some(b) = &billing {
            b.add_feed(c.code.ci_feed());
        }
        c.code.start_sandboxes();
        let (code, ws, accounts) = (c.code.clone(), workspace.clone(), people.accounts.clone());
        workspace.on_event(Box::new(move |e| {
            if e.action == "project.transfer" {
                code.sandbox_project_moved(&e.project);
            }
            // Someone out of an org (removed, gone, or the org deleted): its model gateway stops
            // taking their keys and pauses the accounts they connected (docs/code/gateway.md,
            // "Leaving"), and their own repos aren't shared with it any more
            // (docs/code/collaborators.md). roll code asks whether they're still in it, so a
            // demotion does nothing.
            if let ("org.lost" | "org.remove" | "org.leave", Some(user)) = (e.action.as_str(), &e.subject)
                && let Ok(org) = ws.org(roll_workspace::Scope::All, &e.project)
                && let Some(org_owner) = org.code_owner
                && let Some(person) = accounts.code_owner_id(user).map_err(|e| e.to_string())?
            {
                code.gateway_person_left(&org_owner, &person).map_err(|e| e.to_string())?;
                code.repo_shares_follow(&person).map_err(|e| e.to_string())?;
            }
            Ok(())
        }));
    }
    // The homes and links passes run on one node of a fleet at a time (a singleton lease).
    let search_leads: search::Leads = {
        let (cl, clustered) = (cluster.clone(), cluster.backend_name() != "memory");
        std::sync::Arc::new(move || !clustered || cl.singleton("search:homes"))
    };
    // A search branch stays in the project its parent is at home in (docs/members.md): the
    // members who could branch it reach the copy, and no other project gains it.
    if let Some(s) = &search {
        // `roll_stream` connectors read roll streams' records route in process, as far as whoever
        // linked them may still read the stream (docs/search/guides/roll-streams.md).
        if let Some(st) = &streams {
            s.control.set_streams(std::sync::Arc::new(search::streams_for_search(st.broker.clone(), products_api.routes(), access.clone())));
        }
        // `roll_postgres` connectors read a roll Postgres branch as a reader role of their own, while
        // whoever linked them may still reveal the database (docs/search/architecture.md).
        if let Some(p) = &postgres {
            s.control.set_postgres(std::sync::Arc::new(search::PostgresForSearch { control: p.control.clone(), access: access.clone() }));
        }
        // What each roll Postgres link is doing reaches every canvas its cluster is on, live
        // (docs/workspace.md, "Parts of a resource"): the broadcast only triggers the workspace's
        // durable `resource.changed`, and one it drops under lag is caught by the dashboard's next
        // read of the cluster, whose `status.connectors` is the truth.
        search::connector_states_to_workspace(s.control.connector_events(), workspace.clone());
        // Health alerts post to chat through roll code's installs, and send as far as their maker
        // may still read the cluster, as roll-access decides it on every send.
        s.control.set_alert_chat(std::sync::Arc::new(search::AlertChat { accounts: people.accounts.clone(), code: code.as_ref().map(|c| c.code.clone()) }));
        let a = access.clone();
        s.control.set_alert_makers(std::sync::Arc::new(move |maker, cluster| match maker {
            // An operator's scoped token: while the gate would honour it and it still reaches the
            // cluster.
            search_control::alerts::Maker::Token(grant) => a.grant_reaches(grant, "search", "cluster", cluster, roll_auth::scope::Action::Read),
            search_control::alerts::Maker::Person(user) => a.person_reaches(user, "search", "cluster", cluster, roll_auth::scope::Action::Read),
        }));
        // An export to a collector runs while whoever set it may still administer the cluster
        // (setting one takes admin): a demoted member's or a revoked token's pauses.
        let a = access.clone();
        s.control.set_export_makers(std::sync::Arc::new(move |maker, cluster| match maker {
            search_control::alerts::Maker::Token(grant) => a.grant_reaches(grant, "search", "cluster", cluster, roll_auth::scope::Action::Admin),
            search_control::alerts::Maker::Person(user) => a.person_reaches(user, "search", "cluster", cluster, roll_auth::scope::Action::Admin),
        }));
        s.control.on_branch(search::home_branches(workspace.clone()));
        // A branch is made only in its parent's project: search checks a request's against it.
        s.control.set_home_of(search::home_of(workspace.clone()));
        // A home hands a cluster to its project.
        search::members(&s.control, &workspace);
        // A remote link works only while whoever linked it may still administer its target, as
        // roll-access decides it now (a removed or demoted member's links stop at once).
        let a = access.clone();
        s.control.set_link_makers(std::sync::Arc::new(move |maker, target| a.person_reaches(maker, "search", "cluster", target, roll_auth::scope::Action::Admin)));
        // A purged cluster leaves every canvas and its home (its id is never given out again).
        let ws = workspace.clone();
        s.control.on_purged(Box::new(move |id| {
            if let Err(e) = ws.forget_resource(roll_workspace::Kind::Search, id) {
                tracing::warn!(cluster = id, error = %e, "taking a purged search cluster off its projects failed");
            }
        }));
    }
    // roll packages (docs/packages/README.md): an OCI registry under roll code's owners, its
    // callers decided through roll code and roll-access on every request.
    if let (Some(c), true) = (&code, on.on(Product::Packages)) {
        let deps = packages::Deps { code: c.code.clone(), access: access.clone(), accounts: people.accounts.clone(), workspace: workspace.clone(), billing: billing.clone(), cluster: cluster.clone() };
        let node = packages::start(&args, &home, &storage, deps).await?;
        if let Some(a) = &apps {
            node.connect_apps(a.apps.clone());
        }
        let _ = packages_slot.0.set(node.packages.clone());
        router = router.merge(node.packages.router());
    }
    // Members' handles and addresses, and invite links to the dashboard (docs/members.md).
    workspace.set_people(std::sync::Arc::new(people.clone()));
    workspace.set_web_url(&args.web_url);
    // Its tokens are roll-access's: grants for syncs a token made, workload tokens for identities.
    // Gateways into private networks: their links follow leases on the node's cluster.
    let gateways = secrets::gateway::Gateways::new(cluster.clone(), access.clone() as std::sync::Arc<dyn roll_auth::Grants>, args.code_webhook_allow_private.unwrap_or(!auth.enforcing()));
    // A Postgres project in a workspace project (its home, a canvas, a service's link) has
    // members, and a project admin holds its owner role: the operator's SQL there never runs as
    // the superuser (docs/members.md). Links are roll apps' to say: on this node it says; on a
    // fleet node without it nobody here can, which counts as linked; alone, nothing links one.
    if let Some(pg) = &postgres {
        let (here, alone) = (apps.as_ref().map(|a| a.apps.clone()), cluster.backend_name() == "memory");
        pg.control.set_homed(workspace::postgres_homed(workspace.clone(), move |id| match &here {
            Some(a) => a.store.linking(apps_control::model::LinkKind::Postgres, id).ok().map(|s| !s.is_empty()),
            None if alone => Some(false),
            None => None,
        }));
    }
    let secrets = secrets::open(&args, &home, workspace.clone(), !auth.enforcing(), products_api.clone(), access.clone(), people, gateways.clone(), cluster.clone(), apps.as_ref().map_or_else(|| secrets::AppsAt::Not(cluster.clone()), |a| secrets::AppsAt::Here(a.apps.clone())), postgres.as_ref().map(|p| secrets::pg_sql(p.control.clone())))?;
    // What canvases, homes and roll secrets' links kept of search clusters from before is put
    // right (docs/search/architecture.md, "Who sees a cluster"): the canvases first, before the
    // API listens (below), so no request acts on a home from before; then the links, which look
    // the clusters up on them.
    if let Some(s) = &search {
        let (c, ws, leads) = (s.control.clone(), workspace.clone(), search_leads.clone());
        let led = tokio::task::spawn_blocking(move || {
            let led = leads();
            if led {
                search::fix_homes(&c, &ws);
            }
            led
        })
        .await
        .unwrap_or(false);
        if led {
            let (c, ws, sec) = (s.control.clone(), workspace.clone(), secrets.clone());
            tokio::task::spawn_blocking(move || search::fix_links(&c, &ws, &sec));
        }
        // Both again every few minutes.
        search::passes(&s.control, &workspace, &secrets, search_leads.clone());
    }
    if let Some(p) = &postgres {
        secrets::tell_postgres_decoys(&p.control, secrets.clone());
    }
    // Its counters and gauges, a line a minute beside the cluster's (JSON logs only).
    let _secrets_metrics = logs::SecretsMetrics::start(cluster.node_id().to_string(), secrets.clone());
    code_secrets.set(secrets.clone(), workspace.clone());
    apps_secrets.set(secrets.clone(), workspace.clone());
    storage_secrets.set(secrets.clone());
    // roll search's snapshot repositories resolve their roll:// credentials for their cluster.
    if let Some(s) = &search {
        s.control.set_secrets(std::sync::Arc::new(secrets::ForSearch(secrets.clone())));
    }
    let _ = secrets_envs.0.set(secrets.clone());
    // Someone disabled (an admin, SCIM), no longer an admin, or deleted (docs/accounts.md,
    // "Offboarding"): what was handed out on their say ends now, not at its TTL. Their leases are
    // revoked and their open shares end (roll secrets, as for a removed member), and agents
    // sandboxes holding values they copied stop (a start asks roll secrets again). Run from roll
    // accounts' outbox after the write, off the async threads, each until it succeeds (one
    // failing doesn't run the other again).
    {
        let s = secrets.clone();
        offboarding.on_offboarded("secrets", Box::new(move |user| s.person_offboarded(user).map_err(|e| e.to_string())));
        if let Some(code) = code.as_ref().map(|c| c.code.clone()) {
            let s = secrets.clone();
            offboarding.on_offboarded(
                "code.sandboxes",
                Box::new(move |user| {
                    let theirs = |by: &str| s.made_by(by, user).map_err(|e| e.to_string());
                    tokio::runtime::Handle::current().block_on(code.stop_sandboxes_copied_by(theirs)).map(|_| ()).map_err(|e| e.to_string())
                }),
            );
        }
    }
    // roll secrets' placeholders found leaked (`rlph_`) stop working, like tokens.
    {
        let secrets = secrets.clone();
        access.on_leaked("rlph_", move |secret, why| secrets.revoke_leaked_placeholder(secret, why));
    }
    // Previews' rules name roll secrets' keys only where their writer may reveal them.
    if let Some(e) = &previews_engine {
        let _ = e.reveal.set(std::sync::Arc::new(previews::SecretsReveal(secrets.clone())));
        // roll's word for a preview's own services (`oidc_audiences`).
        let _ = e.issuer.set(std::sync::Arc::new(previews::PreviewIssuer { secrets: secrets.clone(), workspace: workspace.clone() }));
    }
    // Keys a fork's preview never holds: its interception CA and the swap, roll secrets'.
    if let Some((rt, e)) = &preview_hosts {
        let i = std::sync::Arc::new(previews::SecretsIntercepts::new(secrets.clone()));
        let _ = e.intercepts.set(i.clone());
        rt.set_intercepts(i);
    }
    if let Some(c) = &code {
        secrets.set_code_refs(std::sync::Arc::new(secrets::CodeRefs { code: c.code.clone(), access: access.clone(), accounts: offboarding.clone() }));
    }
    // Reach names the services and sandboxes that hold a folder's values.
    secrets.set_reach_holders(std::sync::Arc::new(secrets::ReachHolders { workspace: workspace.clone(), apps: apps.as_ref().map(|a| a.apps.clone()), code: code.as_ref().map(|c| c.code.clone()) }));
    // Secret requests' answer tokens found leaked (`rlq_`) cancel their requests.
    {
        let secrets = secrets.clone();
        access.on_leaked("rlq_", move |token, why| secrets.cancel_leaked_value_request(token, why));
    }
    let secrets_router = roll_secrets::router(secrets.clone()).layer(axum::middleware::map_request(secrets::from_roll_mcp));
    router = router.merge(secrets_router).merge(gateways.router());
    // The home of several regions: its beacon, beaten once a second on one node, asked by the
    // read regions.
    let region_keys = match &regions {
        Some(_) => Some(roll_region::Keys::derive(args.deployment_key().ok_or_else(|| anyhow::anyhow!("regions sign their hops with a key derived from the deployment key: set ROLL_SECRET_KEY"))?)),
        None => None,
    };
    if let Some(r) = regions.as_ref().filter(|r| r.is_home()) {
        router = router.merge(region::beacon_routes(secrets.clone(), access.clone(), r.me.clone()));
        region::beat(secrets.clone(), cluster.clone());
        // Every read region's spool, merged into the one audit chain per project.
        if let Some(keys) = args.deployment_key() {
            region::merge_spools(r, keys, secrets.clone(), access.clone(), cluster.clone())?;
        }
    }
    // A read region: its reads of values audited through its own spool.
    let spool_writers = match (regions.as_ref().filter(|r| !r.is_home()), args.deployment_key()) {
        (Some(r), Some(keys)) => region::start_spools(r, keys, cluster.node_id(), &secrets, &access)?,
        _ => Vec::new(),
    };
    // A node that isn't (or no longer is) sealed answers the unseal with nothing to give.
    router = router.merge(roll_secrets::unseal::unsealed_router());
    // roll search's inference endpoints keyed by a project's secret (a sync rotations follow).
    if search.is_some() {
        router = router.merge(secrets::search_inference(secrets.clone(), workspace.clone(), products_api.clone()));
    }
    products_api.set(router.clone());
    // A product's own credential changes (a password reset, a restore) move live links' digests
    // at once. Layered after the copy above: roll secrets' own rotations say so themselves.
    router = router.layer(axum::middleware::from_fn_with_state((secrets.clone(), products_api.clone()), secrets::source_changes));
    // apps' deploy hooks found leaked (`rlk_`) stop working, like tokens.
    if let Some(a) = &apps {
        let apps = a.apps.clone();
        access.on_leaked("rlk_", move |secret, _why| apps.revoke_leaked_hook(secret));
        let apps = a.apps.clone();
        access.on_leaked("rlr_", move |secret, _why| apps.revoke_leaked_address(secret));
        // The tokens that name a service by its id hold its transfer to another owner.
        a.apps.set_service_grants(std::sync::Arc::new(apps::AccessGrants(access.clone())));
    }
    // …and model gateways' public keys and unclaimed guest links.
    if let Some(c) = &code {
        let code = c.code.clone();
        access.on_leaked("rgk_", move |secret, _why| code.revoke_leaked_gateway_key(secret));
        let code = c.code.clone();
        access.on_leaked("rgl_", move |secret, _why| code.revoke_leaked_gateway_link(secret));
    }
    // …and project invites' (`rlv_`).
    {
        let ws = workspace.clone();
        access.on_leaked("rlv_", move |secret, _why| ws.revoke_leaked_invite(secret));
    }
    // …and previews' deploy hooks (`rlb_`) and bypass secrets (`rpb_`).
    if let Some(e) = previews_engine.clone() {
        let hooks = e.clone();
        access.on_leaked("rlb_", move |secret, _why| hooks.revoke_leaked_hook(secret));
        access.on_leaked("rpb_", move |secret, _why| e.revoke_leaked_bypass(secret));
    }
    // What previews writes into roll code for a grant (a bot asked, a note's work item) is the
    // gate's to decide, as that grant's own request to roll code would be.
    if let Some(e) = &previews_engine {
        let _ = e.gate.set(std::sync::Arc::new(access::PreviewsGate(access.clone())));
    }
    // The audit log streamed to SIEMs (it needs ROLL_SECRET_KEY to keep each sink's secret).
    access::sinks(&access, args.deployment_key(), cluster.clone());
    access::event_hooks(&access, args.deployment_key());
    // Trusted machine clients' issuers' keys: the guarded client roll secrets' identities use.
    let _ = access.oidc_fetch.set(secrets::oidc_fetch(&args, !auth.enforcing()));
    // …and the issuers whose CI tokens open a project's private previews (`bypass_issuers`).
    if let Some((rt, _)) = &preview_hosts {
        rt.set_oidc_fetch(secrets::oidc_fetch(&args, !auth.enforcing()));
    }
    // …and another site's fonts a preview's session replay shows, fetched when it's kept.
    if let Some(e) = &previews_engine {
        let _ = e.outside.set(secrets::page_fetch(args.code_webhook_allow_private.unwrap_or(!auth.enforcing())));
        // …and Neon's API, which a project's own key in roll secrets makes its previews' branches on.
        match roll_previews::neon::Api::new(args.previews_neon_url.as_deref()) {
            Ok(api) => {
                let _ = e.neon.set(api);
            }
            Err(err) => tracing::warn!(error = %err, "previews: Neon's API is off"),
        }
    }
    // Approvals can be posted to a Slack channel through roll code's chat ops.
    if let Some(c) = &code {
        access::chat(&access, &c.code);
        // Tokens that land in a repo are revoked.
        access::leaks(&access, &c.code);
    }
    // roll's MCP server: each tool call is a request through the gated API.
    let tool_sets: Vec<std::sync::Arc<dyn roll_mcp::ToolSet>> = match &code {
        Some(c) => vec![std::sync::Arc::new(access::CodeTools(c.code.clone()))],
        None => Vec::new(),
    };
    // The MCP gateway (docs/mcp.md, "Gateway"): its routes are the API's, so the calls `/v1/mcp`
    // makes for an upstream's tools pass the gate like any other tool's.
    // A project upstream's roll:// credential is read through roll secrets, as whoever chose it.
    let gateway_secrets = std::sync::Arc::new(secrets::ForMcp(secrets.clone())) as std::sync::Arc<dyn roll_mcp::gateway::SecretRefs>;
    // Its stdio servers run on roll apps, as services of their projects.
    let gateway_apps = apps.as_ref().map(|a| std::sync::Arc::new(apps::ForMcp::new(a.apps.clone(), access.clone())) as std::sync::Arc<dyn roll_mcp::gateway::stdio::Apps>);
    logs::watch_bodies(&access);
    let gateway = access::mcp_gateway(&access, args.deployment_key(), Some(gateway_secrets), gateway_apps, auth.enforcing(), access::api_url(&args), args.web_url.clone());
    if let Some(g) = &gateway {
        router = router.merge(roll_mcp::gateway::routes(g.clone()));
        logs::GatewayMetrics::start(g);
        // Upstreams that take people's enterprise sign-ins (docs/mcp.md, "Through a person's
        // enterprise sign-in"): roll accounts trades the ID-JAG, and a sign-in that ends drops the
        // tokens it gave (each use checks again too).
        g.set_enterprise(std::sync::Arc::new(access::GatewayEnterprise(offboarding.clone())));
        // A bot's turn uses a person's own sign-in only as that person's own bot, asked of roll
        // code on every call (docs/mcp.md, "A person's own connections").
        if let Some(c) = &code {
            g.set_bots(std::sync::Arc::new(platform::GatewayBots(std::sync::Arc::downgrade(&c.code))));
        }
        let gw = g.clone();
        offboarding.on_sso_ended(Box::new(move |ended| {
            let (Ok(rt), g) = (tokio::runtime::Handle::try_current(), gw.clone()) else { return };
            rt.spawn(async move {
                match ended {
                    roll_accounts::ema::SsoEnded::Person(u) => g.enterprise_ended(Some(&u), None).await,
                    roll_accounts::ema::SsoEnded::Connection(c) => g.enterprise_ended(None, Some(&c)).await,
                }
            });
        }));
        // An admin cutting a person off (docs/permissions.md, "Cutting a person off"): their own
        // sign-ins to upstream MCP servers end, each connection's audit row naming who did it.
        let gw = g.clone();
        access.on_person_revoked("upstream_sign_ins", move |user, by| {
            let g = gw.clone();
            Box::pin(async move { g.drop_person(&user, &by).await })
        });
        // Someone who can't sign in any more (disabled or deleted): their own sign-ins to upstream
        // MCP servers end, and the authorization servers are told (docs/mcp.md, "A person's own
        // sign-in"). A demoted admin keeps theirs: it never rested on being an admin.
        let (g, people) = (g.clone(), offboarding.clone());
        offboarding.on_offboarded("mcp.gateway", Box::new(move |user| {
            match people.user(user) {
                Ok(u) if !u.disabled => return Ok(()),
                Ok(_) | Err(roll_accounts::Error::NotFound(_)) => {}
                Err(e) => return Err(e.to_string()),
            }
            tokio::runtime::Handle::current().block_on(g.person_offboarded(user))
        }));
    }
    let platform_products = mcp_products.clone();
    let mcp_config = roll_mcp::Config { api_url: access::api_url(&args), web_url: args.web_url.clone(), locked: auth.enforcing(), products: mcp_products, trial: trial_products, access: Some(access.clone()), inspector: access::mcp_inspector(), gateway };
    let mut gated = auth.layer(router.clone());
    if let Some(q) = &queues {
        gated = gated.layer(axum::middleware::from_fn_with_state(q.broker.clone(), mq_control::api::which_vhost));
    }
    door.set_gated(gated.clone());
    // roll secrets' links act through the gate as whoever asked (a Postgres link's rotation
    // through roll apps).
    products_api.set_gated(gated.clone());
    // roll code's agents relay acts on a caller's behalf through the gate too.
    if let Some(c) = &code {
        c.code.relay_through(gated.clone());
        // Searches across repos keep a scoped grant's repos before cutting a page.
        c.code.set_grant_reach(std::sync::Arc::new(access::CodeReach(access.clone())));
        // Its own MCP server's flow guard decides by roll-access's policy and catalogue.
        c.code.set_flow_policy(std::sync::Arc::new(access::CodeFlow(access.clone())));
        // Bots' turns reach roll's platform with a grant of their own (docs/code/bots.md §5.14).
        c.code.set_platform(std::sync::Arc::new(platform::BotPlatform { access: access.clone(), accounts: platform_accounts.clone(), workspace: workspace.clone(), products: platform_products, apps: apps.as_ref().map(|a| a.apps.clone()) }));
        access.set_grant_events(std::sync::Arc::new(platform::BotGrantEvents(std::sync::Arc::downgrade(&c.code))));
        // Automations (bots' turns among them) start only now: a held turn read before the orgs
        // were plugged in saw its asker reach nothing and was refused.
        c.code.release_automations();
    }
    // A press on one of roll apps' cards in chat is a request through the gate as that person.
    if let Some(a) = &apps {
        a.apps.set_gated(gated.clone());
        door.set_apps(a.apps.clone());
        // A rollback with its data asks roll-access whether its caller may rewind each database.
        let _ = a.access.set(access.clone());
        // What it loaded before it had roll-access and roll previews is read again now.
        a.apps.read_unread_now();
    }
    // MCP Events' webhooks: each due subscription's feed read through the gate as its grant.
    roll_mcp::events::spawn_deliveries(gated.clone(), access.clone(), mcp_config.products.clone());
    let mcp = roll_mcp::routes(gated, mcp_config, tool_sets);
    router = router.merge(mcp);
    // The operator token in front of every product's routes (auth.rs); `/v1/info`, OAuth's public
    // endpoints and the 404s of products that are off answer before it. The gated router merges
    // last so its fallback (401 without the token) stays the fallback. It's a fallback of its own,
    // not axum's default: a later merge (apps' forwarded traffic, the edge) keeps a custom one but
    // swaps a default one for the merged router's, which has no gate, CORS or access line, and a
    // 404 without CORS reads in a browser as rolld being unreachable.
    let router = router.fallback(|| async { axum::http::StatusCode::NOT_FOUND });
    let router = on
        .info_route(trial, cluster.node_id().to_string())
        .merge(on.off_routes())
        .merge(auth.counted(roll_access::oauth::public_router(access.clone())))
        .merge(auth.gate("api", router))
        .layer(axum::middleware::from_fn(zero_bytes::front));
    let router = match &queues {
        Some(q) => router.layer(axum::middleware::from_fn_with_state(q.broker.clone(), mq_control::api::which_vhost)),
        None => router,
    };
    // The home of several regions: each write's answer, roll secrets' and those of the products a
    // read region's reads rest on (a new token, a session, a member), carries the beacon `seq` of
    // the beat after it, so the caller's reads in a read region wait for it
    // (docs/secrets/multi-region.md, 4.8). Inside CORS, so a browser reads it and a 400.
    let router = match regions.as_ref().filter(|r| r.is_home()) {
        Some(_) => {
            let s = secrets.clone();
            roll_region::stamp(router, std::sync::Arc::new(move || s.beacon().map_err(|e| e.to_string())), region::stamps)
        }
        None => router,
    };
    // MCP's server card and the AI Catalog answer any origin with CORS of their own (a browser's
    // preflight for `If-None-Match` too), so they sit outside the dashboard's, which would answer
    // that preflight for the dashboard's origins only. `/v1/mcp` itself keeps the dashboard's.
    let card = roll_mcp::card::routes(&access::api_url(&args), &args.web_url, Some(access.clone()));
    // Private unless a product says otherwise (cache.rs): a CDN must never keep a session's answer.
    let mut router = auth.cors(router).merge(card).layer(axum::middleware::from_fn(cache::private_by_default));
    // A read region: roll secrets' metadata from the replica while fresh, everything else to the
    // home as it came. The home: hops the read regions signed, checked first.
    match (&regions, region_keys) {
        (Some(r), Some(keys)) if !r.is_home() => {
            let (s, a) = (secrets.clone(), access.clone());
            let replica: roll_region::Replica = std::sync::Arc::new(move || s.beacon().map_err(|e| e.to_string()));
            let regional = roll_region::Region::new(r.me.clone(), std::sync::Arc::new(region::Forward::new(r, keys)?), replica)
                .spools(spool_writers)
                .client(std::sync::Arc::new(move |req| roll_access::evaluate::client_ip(req, &a.config).map(|ip| ip.to_string())));
            let regional = std::sync::Arc::new(regional);
            regional.spawn();
            router = roll_region::layer(router, regional, region::served).layer(axum::middleware::from_fn(logs::access));
        }
        (Some(r), Some(keys)) => router = region::accept_hops(router.layer(axum::middleware::from_fn(logs::access)), keys, r.regions.clone()),
        _ => router = router.layer(axum::middleware::from_fn(logs::access)),
    }
    if let Some(c) = &code {
        router = c.router(router);
    }
    // roll apps' public traffic another node forwarded to this one (a service it owns): to apps'
    // public router, not the API (which has no route for an app's paths).
    if let Some(a) = &apps {
        router = apps_control::public::with_forwarded(router, a.apps.clone());
    }
    if let Some((rt, _)) = &preview_hosts {
        router = router.layer(axum::middleware::from_fn_with_state(rt.clone(), roll_previews::runtime::route));
    }
    // In a cluster, requests from other nodes are verified first; a verified hop of roll's own work
    // for a grant (an MCP Events delivery sent on to a repo's owner) is that work here too, and so
    // is the MCP gateway's call to a stdio server's service this node owns (its signed mark).
    if cluster.backend_name() != "memory" {
        router = router.layer(axum::middleware::from_fn(auth::act_as_from_hop));
        if apps.is_some() {
            router = router.layer(axum::middleware::from_fn(apps_control::mcp_env::from_hop));
        }
        router = router.layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded));
    }
    // roll cloud's public listeners (ROLL_EDGE); the internal API gains /healthz.
    let products = edge::Products {
        api: router.clone(),
        pg: postgres.as_ref().map(|p| p.proxy.clone()),
        redis: redis.as_ref(),
        sqlite: databases.as_ref().and_then(|d| d.sqlite_data()),
        mysql: databases.as_ref().and_then(|d| d.mysql_front.clone()),
        streams: streams.as_ref().map(|s| s.broker.clone()),
        tasks: tasks.as_ref().map(|t| t.router()),
        storage: storage_svc.as_ref().map(|s| s.s3_router()),
        nosql: nosql.as_ref(),
        queues: queues.as_ref(),
        search: search.as_ref().map(|s| s.rest_router()),
        apps: apps.as_ref().map(|a| a.public_router()),
        custom_domains: apps.as_ref().map(|a| a.custom_domains()),
        auth: &auth,
    };
    // Connections other nodes splice here, on every cluster node (the edge or not).
    let splice = edge::splice_routes(&cluster, &products)?;
    let edge = edge::Edge::start(&args, &storage, products, std::sync::Arc::new(edge::ClusterSingleton(cluster.clone()))).await?;
    let edge_drain = edge.as_ref().map(|e| e.drain());
    let policy_read = access::policy_first(&access, edge_drain.clone());
    let mut router = edge::internal(router, edge.as_ref());
    if let Some(s) = splice {
        router = router.merge(s);
    }
    if let Some(p) = &postgres {
        router = router.merge(pg_control::cluster::internal_router(p.control.clone()));
    }
    if let Some(r) = &redis {
        router = r.internal(router);
    }
    if let Some(d) = &databases {
        router = d.internal(router);
    }
    if let Some(s) = &search {
        router = s.internal(router);
    }

    // Everything that serves until it fails; any of them ending ends the process.
    type Serving<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + 'a>>;
    // They're polled by one task, this one, which accepts most products' connections. So whatever does more than that has a task
    // of its own (`apart`).
    let mut serving: Vec<Serving<'_>> = vec![Box::pin(apart(edge::serve(edge)))];
    if let Some(p) = &postgres {
        let (proxy, addr) = (p.proxy.clone(), args.proxy);
        serving.push(Box::pin(async move { proxy.serve_listener(listen::bind(addr)?).await }));
        let control = p.control.clone();
        serving.push(Box::pin(apart(async move {
            reconciler::run(control).await;
            Ok(())
        })));
    }
    let redis_listeners = redis.as_mut().and_then(|r| r.listeners.take());
    if let (Some(r), Some((resp, http))) = (&redis, redis_listeners) {
        serving.push(Box::pin(r.serve_resp(resp)));
        serving.push(Box::pin(r.serve_rest(http)));
    }
    let sqlite_listener = databases.as_mut().and_then(|d| d.sqlite_listener.take());
    if let (Some(l), Some(data)) = (sqlite_listener, databases.as_ref().and_then(|d| d.sqlite_data())) {
        serving.push(Box::pin(databases::serve_data(l, roll_auth::from_outside(data))));
    }
    let mysql_listener = databases.as_mut().and_then(|d| d.mysql_listener.take());
    if let (Some(l), Some(front)) = (mysql_listener, databases.as_ref().and_then(|d| d.mysql_front.clone())) {
        serving.push(Box::pin(async move { Ok(front.listen(l).await?) }));
    }
    let kafka = streams.as_mut().and_then(|s| s.kafka.take());
    if let (Some(s), Some(kafka)) = (&streams, kafka) {
        serving.push(Box::pin(stream_broker::server::serve_on(s.broker.clone(), kafka)));
        let broker = s.broker.clone();
        serving.push(Box::pin(apart(async move {
            broker.run().await;
            Ok(())
        })));
    }
    if let Some(st) = storage_svc.as_mut() {
        let serve = st.serve();
        serving.push(Box::pin(async move { Ok(serve.await?) }));
    }
    if let Some(q) = &queues {
        serving.push(Box::pin(q.serve()));
    }
    if let Some(n) = &nosql {
        serving.push(Box::pin(n.serve()));
    }
    if let Some(s) = &search {
        serving.push(Box::pin(s.serve()));
    }
    if let Some(a) = &apps {
        serving.push(Box::pin(a.serve()));
    }

    // A sealed start kept its listener: connections waited in its backlog while products started.
    let bound = match api_listener {
        Some(l) => l,
        None => listen::bind(args.api)?,
    };
    let private = args.code.cluster.listen.map(listen::bind).transpose()?;
    info!(addr = %args.api, products = %on, "control API listening");
    if let Some(l) = &private {
        info!(addr = %l.local_addr()?, "control API listening for the other nodes (--cluster-listen)");
    }
    // `closing`: the API stops taking connections and finishes the requests it has. `handing`: under
    // the supervisor, the shared listener stops at once when this process hands over to the next.
    let (close, closing) = tokio::sync::watch::channel(false);
    let (hand, handing) = tokio::sync::watch::channel(false);
    // Under the supervisor the API's socket is shared with the process this one takes over from,
    // which keeps answering on it until this one is ready (`ready`, below).
    let (ready_tx, ready) = tokio::sync::watch::channel(!listen::supervised());
    // The requests on either that a stop waits for longer.
    let asked = roll_edge::drain::Asked::default();
    let shared = {
        let (router, asked, mut ready, mut closing, mut handing) = (router.clone(), asked.clone(), ready.clone(), closing.clone(), handing);
        async move {
            tokio::select! {
                _ = ready.wait_for(|r| *r) => {}
                _ = closing.wait_for(|c| *c) => return Ok(()),
                _ = handing.wait_for(|h| *h) => return Ok(()),
            }
            let stop = async move {
                tokio::select! {
                    _ = closing.wait_for(|c| *c) => false,
                    _ = handing.wait_for(|h| *h) => true,
                }
            };
            serve_api(bound, router, asked, stop).await
        }
    };
    let own = {
        let (asked, mut closing) = (asked.clone(), closing.clone());
        async move {
            match private {
                Some(l) => {
                    serve_api(l, router, asked, async move {
                        let _ = closing.wait_for(|c| *c).await;
                        false
                    })
                    .await
                }
                None => Ok(()),
            }
        }
    };
    // Both listeners until both are done: the shared one may stop long before the other.
    let api = apart(async move {
        let (a, b) = tokio::join!(shared, own);
        a.and(b)
    });
    tokio::pin!(api);
    // Written once the branches above it have been polled: every listener is bound by then. Under
    // the supervisor, once the edge has a certificate to serve, this process says it's ready
    // (`ROLL_READY_FILE`). Started held, it has read roll's policy by then too, and it takes
    // connections on the shared listeners only once told to (SIGHUP), and says it does
    // (`ROLL_SERVING_FILE`): the supervisor hands over then.
    let announce = async {
        if let Some(path) = &args.addr_file {
            listen::announce(path, &listeners, false)?;
        }
        if let Some(e) = &args.evaluation {
            eval::announce(e, args.api);
        }
        if listen::supervised() {
            if let Some(d) = &edge_drain {
                d.serving().await;
            }
            let write = |var: &str, what: &[u8]| match std::env::var_os(var).filter(|p| !p.is_empty()) {
                Some(path) => std::fs::write(&path, what).map_err(|e| anyhow::anyhow!("{var} {}: {e}", std::path::Path::new(&path).display())),
                None => Ok(()),
            };
            #[cfg(unix)]
            if let Some(go) = go.as_mut() {
                let mut policy = policy_read.clone();
                let _ = policy.wait_for(|read| *read).await;
                code_sql::starting(false);
                write("ROLL_READY_FILE", b"ready\n")?;
                info!("ready, held: taking connections once the supervisor switches to this process");
                go.recv().await;
            }
            // Joined held (a cluster), it was placed nothing: now the other nodes may place keys
            // here (its own API has answered since the products started). It fails, and the
            // supervisor keeps the old process serving, rather than serve out of placement.
            let c = cluster.clone();
            tokio::task::spawn_blocking(move || c.serve()).await??;
            code_sql::starting(false);
            if let Some(d) = &edge_drain {
                d.set_held(false);
            }
            let _ = ready_tx.send(true);
            supervise::own_oom_score(supervise::OOM_SERVING);
            write("ROLL_READY_FILE", b"ready\n")?;
            write("ROLL_SERVING_FILE", b"serving\n")?;
            info!("taking connections on the shared listeners");
            // The process before this one is gone by then, or is ended.
            let (room, copies) = (room.clone(), redis.as_ref().map(|r| r.control.copies.clone()));
            tokio::spawn(async move {
                tokio::time::sleep(supervise::retire_deadline()).await;
                room.halve(false);
                if let Some(c) = copies {
                    c.halve(false);
                }
            });
        } else {
            code_sql::starting(false);
        }
        std::future::pending::<anyhow::Result<()>>().await
    };
    use futures::FutureExt;
    // When it was asked to stop, if it was, and what went wrong.
    let serve = async {
        tokio::select! {
            biased;
            r = &mut api => (None, r.map_err(anyhow::Error::from)),
            (r, ..) = futures::future::select_all(serving) => (None, r),
            (grace, left, since) = stop(code.as_ref(), queues.as_ref(), databases.as_ref(), &cluster, &args, &room, &hand, &mut signals) => {
                metrics.flush();
                // Queue clients go while the API finishes its requests: gradually, so they don't
                // all reconnect at once (a node alone closes them quickly, as it always did).
                let clustered = cluster.backend_name() != "memory";
                let close_clients = async {
                    if let Some(q) = &queues {
                        q.close_clients(if clustered { grace } else { std::time::Duration::from_secs(2) }).await;
                    }
                };
                let finish_storage = async {
                    if let Some(st) = &storage_svc {
                        st.node.finish(left).await;
                    }
                };
                let close_sockets = async {
                    if let Some(d) = &databases {
                        d.drain(grace).await;
                    }
                };
                let (finished, (), (), ()) = tokio::join!(finish_requests(api, &close, grace, left, &asked), close_clients, finish_storage, close_sockets);
                if postgres.as_ref().is_some_and(|p| p.control.driver.engine().is_none()) {
                    info!("computes keep running and are adopted on next start");
                }
                (Some(since), finished.map_err(anyhow::Error::from))
            }
            r = announce => (None, r),
        }
    };
    let (asked, ended) = std::panic::AssertUnwindSafe(serve).catch_unwind().await.unwrap_or_else(|_| (None, Err(anyhow::anyhow!("serving panicked"))));
    // Whatever ended it, every product stores what it still holds.
    let limit = asked.map_or(last_flush::AFTER_ERROR, |asked| last_flush::limit(last_flush::drain(args.code.drain_timeout(), args.edge.enabled), asked.elapsed()));
    last_flush::end_process_after(limit);
    if let Err(e) = &ended {
        tracing::error!(error = format!("{e:#}"), "stopping: serving failed");
        // Clients mustn't go on writing to a product that has stored its rest, nor other nodes for theirs.
        edge::close();
        let _ = close.send(true);
    }
    type Flushes = Vec<(&'static str, futures::future::BoxFuture<'static, anyhow::Result<()>>)>;
    // The two that confirm writes before they're stored come first, and again as the last step.
    let (mut flushes, mut again) = (Flushes::new(), Flushes::new());
    if let Some(r) = redis {
        let control = r.control.clone();
        again.push(("redis", async move { control.shipper.flush().await }.boxed()));
        flushes.push(("redis", async move { r.shutdown().await }.boxed()));
    }
    if let Some(n) = nosql {
        let control = n.control.clone();
        again.push(("nosql", async move { control.storage.shipper.flush().await }.boxed()));
        flushes.push(("nosql", async move { n.shutdown().await }.boxed()));
    }
    if let Some(p) = postgres {
        // (Computes in Docker outlive this process; an engine's don't.)
        flushes.push(("postgres", async move { p.control.stop_engines().await }.map(Ok).boxed()));
    }
    if let Some(d) = databases {
        flushes.push(("databases", async move { d.shutdown(limit).await }.boxed()));
    }
    if let Some(s) = streams {
        flushes.push(("streams", async move { s.broker.sync_all().await }.map(Ok).boxed()));
    }
    if let Some(s) = search {
        flushes.push(("search", async move { s.shutdown(limit).await }.boxed()));
    }
    if let Some(q) = queues {
        flushes.push(("queues", async move { q.shutdown().await }.map(Ok).boxed()));
    }
    if let Some(st) = storage_svc {
        flushes.push(("storage", async move { st.shutdown().await }.map(Ok).boxed()));
    }
    if let Some(t) = tasks {
        flushes.push(("tasks", async move { t.shutdown().await }.map(Ok).boxed()));
    }
    if let Some(a) = apps {
        flushes.push(("apps", async move { a.shutdown().await }.map(Ok).boxed()));
    }
    let mut unstored = last_flush::all(flushes, limit).await;
    // What the last minute's clients were told.
    let told = async {
        if let Some(m) = database_metrics {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), tokio::task::spawn_blocking(move || m.flush())).await;
        }
    };
    // Audit rows still queued are written before the process goes (a rolling restart keeps them).
    let a = access.clone();
    let access_rows = tokio::task::spawn_blocking(move || a.store.flush_audit(last_flush::LAST_STEP));
    let code_rows = async {
        let Some(c) = &code else { return true };
        let c = c.code.clone();
        tokio::task::spawn_blocking(move || c.flush_mcp_audit(last_flush::LAST_STEP)).await.unwrap_or(false)
    };
    let (access_rows, code_rows, late, ()) = tokio::join!(access_rows, code_rows, last_flush::all(again, std::time::Duration::from_secs(3)), told);
    unstored = unstored.or(late);
    if !access_rows.unwrap_or(false) {
        tracing::error!("some audit rows weren't written before shutdown");
        unstored.get_or_insert_with(|| anyhow::anyhow!("some audit rows weren't written"));
    }
    if !code_rows {
        tracing::error!("some roll code MCP calls' audit rows weren't written before shutdown");
        unstored.get_or_insert_with(|| anyhow::anyhow!("some roll code MCP calls' audit rows weren't written"));
    }
    room_metrics.flush();
    logs::stop_ends();
    info!("shut down");
    ended?;
    unstored.map_or(Ok(()), Err)
}

/// roll postgres: the control plane (computes in Docker) and the proxy.
struct Postgres {
    control: std::sync::Arc<Control>,
    proxy: std::sync::Arc<Proxy<pg_control::control::ProxyRouter>>,
}

impl Postgres {
    /// Run projects while this node holds their leases (a cluster node; nothing on the memory
    /// backend, which owns everything).
    fn join(&self, cluster: &std::sync::Arc<roll_cluster::Cluster>) -> anyhow::Result<()> {
        if cluster.backend_name() == "memory" {
            return Ok(());
        }
        let signer = roll_edge::splice::Signer::new(&String::from_utf8_lossy(&cluster.config().secret))?;
        self.control.join(
            cluster.clone(),
            std::sync::Arc::new(move |to: pg_control::cluster::HopTo| {
                let signer = signer.clone();
                Box::pin(async move {
                    let hop = roll_edge::splice::Hop { product: pg_control::cluster::PRODUCT.into(), tenant: to.host, client: to.client, sni: None, login: None, hops: 0 };
                    let (io, says) = roll_edge::splice::connect_asking(&to.node, &signer, &hop).await?;
                    Ok(pg_control::cluster::Reached { io: Box::new(io), says })
                })
            }),
        )
    }
}

async fn start_postgres(args: &Args, home: &std::path::Path, storage: &StorageConfig) -> anyhow::Result<Postgres> {
    let mut config = Config::local(home.to_path_buf());
    config.public_host = args.public_host.clone();
    config.public_port = args.proxy.port();
    config.mem_mb_per_cu = args.mem_per_cu;
    config.evict_after_s = args.evict_after;
    // A unix socket where Docker can mount one into a container; Docker Desktop can't.
    config.internal_url = args.internal_url.clone().unwrap_or_else(|| match cfg!(target_os = "macos") {
        true => format!("http://host.docker.internal:{}", args.api.port()),
        false => String::new(),
    });
    config.storage = storage.clone();
    config.engine = match args.pg_engine.as_deref().filter(|p| !p.is_empty()) {
        Some(spec) => Some(pg_engine::locate(spec, home).await?),
        None => None,
    };
    config.trial = args.pg_trial;
    let clustered = redis::Redis::clustered(args);
    if clustered {
        anyhow::ensure!(config.engine.is_some(), "Postgres in a cluster needs roll's engine (ROLL_PG_ENGINE): Docker's PostgreSQL keeps its data on one node");
        anyhow::ensure!(matches!(storage, StorageConfig::S3 { .. }), "Postgres in a cluster needs S3 (--s3-bucket): the other nodes can't read a local directory");
        let url = args.code.cluster.system_database.clone().or_else(|| args.code.code_database.clone()).filter(|u| !u.is_empty());
        let url = url.ok_or_else(|| anyhow::anyhow!("Postgres in a cluster needs the system database (ROLL_SYSTEM_DATABASE): every node must see the same catalog"))?;
        let options = code_sql::PgOptions { max_connections: args.db_budget()?.postgres, ca: args.code.code_db_ca.clone(), ..Default::default() };
        config.database = Some((code_sql::Target::Postgres { url, schema: pg_control::store::PG_SCHEMA.into() }, options));
    }
    config.tenant_superuser = args.postgres_tenant_superuser.unwrap_or_else(|| !auth::edge());
    config.compute_networks = args.pg_compute_networks;
    config.learn_answers_at_start = args.pg_learn_at_start;
    if args.pg_pooler {
        config.pooler = Some(pg_control::config::Pooler::default());
        info!("postgres: the pooled URL is on (<endpoint>-pooler)");
    }
    if !config.tenant_superuser {
        info!("postgres: tenants never hold a project's superuser (SQL runs as the branch's own role; the proxy refuses the superuser's logins)");
    }
    // Behind the edge, connection strings name the endpoint's public hostname.
    if let Some(p) = edge::Public::of(args) {
        p.postgres(&mut config);
    }
    let control = Control::new(config).await?;
    info!(storage = %control.objects.description, "durable storage");
    if !clustered {
        reconciler::recover(&control).await?;
    }
    let proxy = std::sync::Arc::new(Proxy::new(api::proxy_router(control.clone()), ProxyConfig { listen: args.proxy, default_endpoint: args.default_endpoint.clone() }));
    Ok(Postgres { control, proxy })
}

/// roll code, running: the control plane and its previews.
struct CodeNode {
    code: std::sync::Arc<code_control::Code>,
    previews: std::sync::Arc<code_preview::Previews>,
    isolation: std::sync::Arc<dyn code_preview::Isolation>,
    _checks: tokio::task::JoinHandle<()>,
}

impl CodeNode {
    /// Requests for preview hosts go to the preview's container, the rest to `router`.
    /// Requests for an owner's model gateway's public address go to its machine, and those for a
    /// sandbox's preview to the sandbox.
    fn router(&self, router: axum::Router) -> axum::Router {
        router
            .layer(axum::middleware::from_fn_with_state(self.previews.clone(), code_preview::route))
            .layer(axum::middleware::from_fn_with_state(self.code.clone(), code_control::agents::public::route))
            .layer(axum::middleware::from_fn_with_state(self.code.clone(), code_control::agents::sandbox::ports::route))
    }
}

/// How long after the signal a process that handed over to the next one on its node may stay for
/// requests that wait for storage: a deploy waits for it on every node.
const SWITCH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Wait for Ctrl-C or SIGTERM; then, in a cluster, hand everything this node owns to the others
/// (the API keeps serving meanwhile) before the process exits. With the edge, that runs once the
/// load balancer has let go and the public listeners stopped accepting (`edge::stopping`).
/// Returns how long the API may then take to finish the requests it still has in flight: what's
/// left of the drain timeout, between 5 and 10 s (an open event stream holds the API until then);
/// how long storage may take for the requests that wait for its next owner: all that's left; and
/// when it was asked to stop.
///
/// SIGUSR2 is the supervisor's handover (`rolld supervise`): the next process already takes
/// connections on the shared listeners, so this one stops accepting there at once (`hand`) and
/// drains as on SIGTERM, without waiting for the load balancer, which keeps sending to the instance.
#[allow(clippy::too_many_arguments)]
async fn stop(code: Option<&CodeNode>, queues: Option<&queues::Queues>, databases: Option<&databases::Databases>, cluster: &roll_cluster::Cluster, args: &Args, room: &budget::room::Room, hand: &tokio::sync::watch::Sender<bool>, signals: &mut StopSignals) -> (std::time::Duration, std::time::Duration, std::time::Instant) {
    let handover = signals.next().await == Signal::Handover;
    let started = std::time::Instant::now();
    logs::stop_begins(cluster.node_id());
    if handover {
        info!("handing over to the next process on this node");
        supervise::own_oom_score(supervise::OOM_RETIRING);
        room.hands_over();
        let _ = hand.send(true);
        // Let the shared API's accept loop close before the edge's health check starts failing.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let timeout = last_flush::drain(args.code.drain_timeout(), args.edge.enabled);
    let clustered = cluster.backend_name() != "memory";
    let grace = move || timeout.saturating_sub(started.elapsed()).clamp(std::time::Duration::from_secs(5), std::time::Duration::from_secs(10));
    let products = async {
        if !clustered {
            return;
        }
        // The edge's delay came out of the same time: the task is killed at a fixed one.
        let timeout = timeout.saturating_sub(started.elapsed()).max(std::time::Duration::from_secs(30));
        // Until this node's clients are gone, the others know it: the owner of a database ends what comes by a node that isn't there.
        let stay = cluster.stay();
        let drained = async {
            match code {
                // roll code stops its own duties too.
                Some(c) if c.code.cluster().is_some() => {
                    info!(timeout_s = timeout.as_secs(), "roll code: draining this node");
                    c.code.drain(timeout).await;
                    info!("roll code: drained");
                }
                _ => {
                    info!(timeout_s = timeout.as_secs(), "draining this node");
                    cluster.drain(timeout).await;
                    info!("drained");
                }
            }
        };
        // Behind the edge, clients of queues and of roll mysql are the edge's connections served here:
        // both close them gradually (they reconnect to other nodes), once every queue and database is
        // another node's. The edge itself lets the clients go that it only carries.
        let clients = async {
            cluster.handed_over().await;
            if args.edge.enabled {
                let of_queues = async {
                    if let Some(q) = queues {
                        q.close_clients(grace()).await;
                    }
                };
                let of_databases = async {
                    if let Some(d) = databases {
                        d.close_clients(grace()).await;
                    }
                };
                tokio::join!(of_queues, of_databases, edge::clients_went());
            }
            drop(stay);
        };
        tokio::join!(drained, clients);
    };
    let edge = edge::stopping(products, handover, timeout).await;
    if clustered && !edge && !handover {
        // Without the edge, a cluster node fails its health check when its drain starts and keeps
        // serving until the load balancer has stopped sending to it (docs/code/cluster.md).
        tokio::time::sleep(cluster::DEREGISTER.saturating_sub(started.elapsed())).await;
    }
    let grace = grace();
    // A node alone has no next owner.
    let all = match (clustered, handover) {
        (false, _) => std::time::Duration::ZERO,
        (_, true) => timeout.min(SWITCH_WAIT),
        _ => timeout,
    };
    (grace, all.saturating_sub(started.elapsed()).max(grace), started)
}

/// Stop taking connections and let the requests in flight finish, for up to `grace`: requests
/// that passed through this node to a repo's owner on another node (forwarded requests, clones,
/// pushes) would otherwise be cut when the process exits. Event streams don't end by themselves,
/// hence the bound; `most` is the one for those that ask for something to be done (`asked`).
async fn finish_requests<F>(mut api: std::pin::Pin<&mut F>, close: &tokio::sync::watch::Sender<bool>, grace: std::time::Duration, most: std::time::Duration, asked: &roll_edge::drain::Asked) -> std::io::Result<()>
where
    F: std::future::Future<Output = std::io::Result<()>>,
{
    let _ = close.send(true);
    let began = tokio::time::Instant::now();
    match tokio::time::timeout(grace, api.as_mut()).await {
        Ok(r) => r,
        Err(_) => {
            tokio::select! {
                biased;
                r = api => return r,
                _ = asked.none() => {}
                _ = tokio::time::sleep_until(began + most.max(grace)) => {}
            }
            let (waited_s, unanswered) = (began.elapsed().as_secs(), asked.count());
            match unanswered {
                0 => info!(waited_s, "only streams and reads are left; closing them"),
                _ => tracing::warn!(waited_s, unanswered, requests = asked.longest(), "requests still in flight after the grace period; closing them"),
            }
            Ok(())
        }
    }
}


/// Open roll code on `storage` with its flags, and start its reviewer, webhooks, GitHub App,
/// checks and previews (`data`: what previews branch).
#[allow(clippy::too_many_arguments)]
async fn start_code(
    args: &Args,
    room: &std::sync::Arc<budget::room::Room>,
    auth: &auth::Auth,
    home: &std::path::Path,
    storage: &StorageConfig,
    data: std::sync::Arc<dyn code_preview::DataBranches>,
    secrets: secrets::ForCode,
    check_keys: previews::CheckKeys,
) -> anyhow::Result<CodeNode> {
    // Blobs are fsynced before a write returns (a local directory; S3 always is durable).
    let objects = pg_storage::Objects::new_durable(storage)?;
    let code_public = args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port()));
    let mut code_config = code_control::Config {
        bots_full_access: args.bots_full_access,
        admin_token: args.code_token.clone().filter(|t| !t.is_empty()),
        operator_token: auth.token(),
        room: Some(room.clone()),
        git_url: args.code_git_url.clone().unwrap_or_else(|| default_git_url(&args.web_url, std::env::var_os("ROLL_WEB_URL").is_some_and(|v| !v.is_empty()), &code_public)),
        api_url: code_public,
        web_url: args.web_url.clone(),
        storage: objects.description.clone(),
        allow_private_webhooks: args.code_webhook_allow_private,
        allow_private_providers: args.code_provider_allow_private,
        allow_private_hosts: args.code_hosts_allow_private,
        // roll's reviewer: ROLL_REVIEW_PROVIDER, ROLL_REVIEW_ANTHROPIC_API_KEY, ROLL_SECRET_KEY, … (docs/code/reviews.md).
        review: {
            let mut review = code_control::ai::AiConfig::from_env();
            review.secret_key = args.deployment_key().cloned();
            review
        },
        // roll code agents' sandboxes: ROLL_SANDBOX_BACKEND, ROLL_MACHINES_API_KEY, … (docs/code/agents.md).
        sandboxes: code_control::agents::sandbox::SandboxConfig { wait_for_namespaces: true, ..code_control::agents::sandbox::SandboxConfig::from_env()? },
        // roll's own machines for checks: ROLL_CI_MACHINES_IMAGE, … (docs/code/ci-hosted.md).
        ci_hosted: code_control::ci_runners::hosted::HostedConfig::from_lookup(|k| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))?,
        // GitHub Actions jobs on roll's machines: ROLL_CI_ACTIONS_IMAGE, … (docs/code/ci-actions.md).
        ci_actions: code_control::ci_runners::actions::ActionsConfig::from_lookup(|k| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))?,
        max_streams_per_caller: args.code_max_streams_per_caller,
        max_streams: args.code_max_streams,
        trust_forwarded_for: args.code_trust_forwarded_for,
        gateway_public_url: match &args.code_gateway_url {
            Some(u) if u.trim().is_empty() => None,
            Some(u) => Some(u.trim().trim_end_matches('/').to_string()),
            // Behind the edge `edge::configure` set it; anywhere else it's off until it's set.
            None => None,
        },
        // Sandboxes' previews, beside roll code's own (`code_preview`): https behind the edge.
        sandbox_preview_url: {
            let domain = args.code_preview_domain.trim_matches('.').to_ascii_lowercase();
            Some(domain).filter(|d| !d.is_empty()).map(|d| if args.edge.enabled { format!("https://{d}") } else { format!("http://{d}:{}", args.api.port()) })
        },
        ..code_control::Config::local(home.to_path_buf())
    };
    args.code.apply(&mut code_config, &args.public_host, args.api)?;
    if args.code.cluster.system_db_connections.is_some()
        && let Some(d) = code_config.database.as_mut()
    {
        d.connections = args.db_budget()?.code;
    }
    // Docker on this host, or a Fargate task per run (ROLL_CODE_RUNNER; isolation.rs).
    // Where every preview's own network takes its subnet, roll code's single-container ones too.
    code_preview::docker::set_networks(args.previews_networks);
    let isolation = isolation::setup(home, &mut code_config.sandboxes, args.deployment_key()).await?;
    let code = code_control::Code::open(code_config, objects)?;
    // The engine starts once main has plugged in orgs, the gate and secrets (below, then main).
    code.defer_automations();
    match (&code.config.database, code.cluster()) {
        (_, Some(c)) => info!(node = %c.node_id(), url = %c.config().advertise_url, backend = c.backend_name(), "roll code: cluster node (data on Postgres)"),
        (Some(_), None) => info!("roll code: one node on Postgres"),
        (None, None) => info!("roll code: one node on SQLite"),
    }
    code.start_reviewer();
    // Webhook deliveries pick up where they left off (landings while the daemon was down too).
    code.start_webhooks();
    code::end_unfinished_uploads(&code, storage);
    // Sandboxes' reconcilers (on a cluster each starts where its owner's agents are).
    if let Some(b) = code.sandboxes.backend_name() {
        info!(backend = b, "roll code: sandboxes on");
    }
    if code.config.ci_hosted.is_some() {
        info!("roll code: checks run on roll's own machines");
    }
    // Temporary machines' lifetimes (docs/code/agents.md, "Roles"), across restarts.
    code.start_machine_expiry();
    // Bots' turns that may run in full access are guarded whatever the switch says now.
    code.start_bot_guards();
    // After a key rotation, what only the previous key opens is sealed again with the current one.
    code.start_reseal();
    // Linear: roll's OAuth app (ROLL_LINEAR_CLIENT_ID, ROLL_LINEAR_CLIENT_SECRET,
    // ROLL_LINEAR_WEBHOOK_SECRET; docs/code/automations.md "Linear"). API keys work without it.
    let linear = code_control::agents::linear::LinearConfig::from_env();
    if linear.oauth().is_some() {
        info!(webhook = linear.webhook_secret.is_some(), "roll code: Linear app configured");
    }
    code.configure_linear(linear);
    match &code.config.review.hosted {
        Some(h) => info!(provider = %h.provider, "roll code: hosted reviewer configured"),
        None => info!("roll code: no hosted reviewer (owners can bring their own key)"),
    }
    // GitHub-connected repos, when ROLL_GITHUB_APP_ID and friends are set (docs/code/github-app.md).
    if code_control::github::enable_from_env(&code)? {
        info!("roll code: GitHub App configured");
    }
    // Slack and Discord for the agents, when ROLL_SLACK_* / ROLL_DISCORD_* are set (docs/code/chatops.md).
    if code_control::chatops::enable_from_env(&code)? {
        info!("roll code: chat ops configured");
    }
    // Checks and previews: containers or Fargate tasks, with previews branching roll Postgres and Redis.
    let previews = code_preview::Previews::new(
        code_preview::PreviewConfig {
            domain: args.code_preview_domain.trim_matches('.').to_ascii_lowercase(),
            port: Some(args.api.port()),
            ..Default::default()
        },
        Some(data),
        isolation.clone(),
    );
    // On Docker, each check is a container of its own over the repo's blessed state
    // (ROLL_CODE_NODE_*, ROLL_CODE_RUNNER_*; docs/code/ci.md); on Fargate each is a task.
    let runner = match isolation.name() {
        "docker" => {
            let get = |k: &str| std::env::var(k).ok();
            code_preview::docker::Hardening::from_env(get)?.install();
            let config = code_preview::PoolConfig::from_env(get)?;
            // The blessed state is made through the daemon's own socket; without one, every
            // check is cold.
            match code_preview::engine::Engine::local() {
                Some(engine) => {
                    info!(node_cpus = config.node.cpus(), node_memory_mb = config.node.memory_mb, disk_mb = config.disk_mb, "roll code: checks over blessed states");
                    let pool = code_preview::Pool::new(code_preview::pool::docker::DockerBackend::new(engine), config);
                    code_preview::CheckRunner::pooled(isolation.clone(), pool)
                }
                None => {
                    tracing::warn!("roll code: Docker isn't a local socket here; checks run cold, in containers of their own");
                    code_preview::CheckRunner::new(isolation.clone(), args.code_runner_concurrency)
                }
            }
        }
        _ => code_preview::CheckRunner::new(isolation.clone(), args.code_runner_concurrency),
    }
    .with_secrets(std::sync::Arc::new(secrets.clone()))
    .with_preview_keys(std::sync::Arc::new(check_keys));
    // What a run costs where it runs: AWS's rates on Fargate, the operator's on their own node.
    let runner = match code_preview::RunnerRates::from_lookup(isolation.name(), |k| std::env::var(k).ok())? {
        Some(r) => {
            info!(vcpu_hour_nanos = r.rates.vcpu, gb_hour_nanos = r.rates.memory_gb, "roll code: CI runs metered");
            runner.with_rates(r)
        }
        None => {
            info!("roll code: CI runs cost nothing here (no runner rates: ROLL_CODE_RUNNER_RATES)");
            runner
        }
    };
    code.set_secret_env(std::sync::Arc::new(secrets));
    let checks = code_preview::start(&code, std::sync::Arc::new(runner), previews.clone());
    Ok(CodeNode { code, previews, isolation, _checks: checks })
}


/// Ctrl-C, or SIGTERM from a supervisor (systemd, ECS, Kubernetes) during a rolling upgrade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    /// Ctrl-C or SIGTERM: stop.
    Stop,
    /// SIGUSR2, from `rolld supervise`: the next process on this node takes over.
    Handover,
}

/// Ctrl-C, SIGTERM and SIGUSR2, listened for from the start ([`run_with`]).
struct StopSignals {
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
    #[cfg(unix)]
    int: tokio::signal::unix::Signal,
    #[cfg(unix)]
    usr2: tokio::signal::unix::Signal,
}

impl StopSignals {
    fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(StopSignals { term: signal(SignalKind::terminate())?, int: signal(SignalKind::interrupt())?, usr2: signal(SignalKind::user_defined2())? })
        }
        #[cfg(not(unix))]
        Ok(StopSignals {})
    }

    /// The next one (or the first, if it came while the node started).
    async fn next(&mut self) -> Signal {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.term.recv() => Signal::Stop,
                _ = self.int.recv() => Signal::Stop,
                _ = self.usr2.recv() => Signal::Handover,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            Signal::Stop
        }
    }
}

/// `work` on a task of its own, for as long as this is polled: what waits there keeps nothing waiting here, nor the other way round.
async fn apart<T: Send + 'static, E: From<tokio::task::JoinError> + Send + 'static>(work: impl std::future::Future<Output = Result<T, E>> + Send + 'static) -> Result<T, E> {
    let mut task = tokio::task::JoinSet::new();
    task.spawn(work);
    // (Dropped with this, it ends the task.)
    task.join_next().await.expect("one task")?
}

/// The control API on `listener` until `stop` resolves, then its requests in flight. `stop` says
/// whether another process takes over: a connection taken by then may have its request on the way,
/// so it's served first, for a few seconds at most (`roll_edge::drain::HANDOVER_LINGER`).
async fn serve_api(listener: tokio::net::TcpListener, router: axum::Router, asked: roll_edge::drain::Asked, stop: impl std::future::Future<Output = bool> + Send + 'static) -> std::io::Result<()> {
    let drain = roll_edge::Drain::new();
    let listener = axum::serve::ListenerExt::tap_io(listen::Api::new(listener, drain.clone()), |_| {});
    let stopping = drain.clone();
    let router = router.layer(axum::middleware::from_fn(move |mut req: axum::extract::Request, next: axum::middleware::Next| {
        let (stopping, asked) = (stopping.clone(), asked.clone());
        async move {
            let held = asked.request(req.method());
            req.extensions_mut().insert(held.route());
            let mut resp = next.run(req).await;
            roll_edge::http::close_with_answer(&stopping, &mut resp);
            let held = asked.answer(held, resp.status(), resp.headers());
            roll_edge::http::until_sent(resp, held)
        }
    }));
    // Client addresses reach handlers (roll code counts anonymous event streams per address).
    let make = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let stop = async move {
        if stop.await {
            drain.set_relieved();
            drain.stop(std::time::Duration::ZERO, std::time::Duration::ZERO, async {}).await;
        }
    };
    axum::serve(listener, make).with_graceful_shutdown(stop).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Without `ROLL_WEB_URL`, links follow the dashboard's own origin; a set one, or the edge's,
    /// is kept.
    #[test]
    fn the_web_url_follows_the_dashboards_origin_when_unset() {
        let web = |url: &str, set: bool, dashboard: Option<&str>| web_url_from_dashboard(url, set, dashboard);
        assert_eq!(web(DEFAULT_WEB_URL, false, Some(" https://dash.example/ , https://b.example")).as_deref(), Some("https://dash.example"));
        assert_eq!(web(DEFAULT_WEB_URL, false, None), None);
        assert_eq!(web(DEFAULT_WEB_URL, true, Some("https://dash.example")), None);
        assert_eq!(web("https://roll.example", false, Some("https://dash.example")), None);
    }

    /// Clone URLs are the web app's (`<web>/owner/repo.git`) wherever rolld knows where it is, and
    /// the API's `/git` where `web_url` is only the built-in guess.
    #[test]
    fn clone_urls_are_the_web_apps_where_its_address_is_known() {
        let api = "http://127.0.0.1:7171/";
        assert_eq!(default_git_url("https://dash.example/", false, api), "https://dash.example");
        assert_eq!(default_git_url(DEFAULT_WEB_URL, true, api), DEFAULT_WEB_URL);
        assert_eq!(default_git_url(DEFAULT_WEB_URL, false, api), "http://127.0.0.1:7171/git");
    }

    /// Every flag has a unique id (clap's own checks), and the roll code cluster flags reach
    /// roll code's config.
    #[test]
    fn flags_are_consistent_and_cluster_flags_configure_roll_code() {
        Args::command().debug_assert();
        let args = Args::parse_from([
            "rolld",
            "--code-only",
            "--code-database",
            "postgres://roll:pw@db:5432/roll",
            "--code-db-connections",
            "8",
            "--code-cluster-secret",
            "0123456789abcdef0123",
            "--code-node-id",
            "n1",
            "--code-git-memory-budget",
            "256",
            "--code-git-max-request-memory",
            "64",
            "--code-git-memory-wait-secs",
            "5",
        ]);
        assert!(args.code_only);
        let mut config = code_control::Config::local(PathBuf::from("/tmp/x"));
        args.code.apply(&mut config, "10.0.0.7", "0.0.0.0:7070".parse().unwrap()).unwrap();
        let d = config.database.as_ref().unwrap();
        assert_eq!((d.connections, d.store_schema.as_str(), d.control_schema.as_str()), (8, "code_store", "code_control"));
        assert!(!format!("{d:?}").contains("pw"), "the password isn't printed");
        let c = config.cluster.as_ref().unwrap();
        assert_eq!((c.node_id.as_str(), c.advertise_url.as_str()), ("n1", "http://10.0.0.7:7070"));
        assert_eq!((config.git_memory_budget_bytes, config.git_max_request_memory_bytes), (256 << 20, Some(64 << 20)));
        assert_eq!(config.git_memory_wait, std::time::Duration::from_secs(5));
        // A cluster needs Postgres; a single node may use it without one.
        let no_db = Args::parse_from(["rolld", "--code-cluster-secret", "0123456789abcdef0123"]);
        assert!(no_db.code.apply(&mut code_control::Config::local(PathBuf::from("/tmp/x")), "h", "0.0.0.0:1".parse().unwrap()).is_err());
        let single = Args::parse_from(["rolld", "--code-database", "postgres://db/roll"]);
        let mut config = code_control::Config::local(PathBuf::from("/tmp/x"));
        single.code.apply(&mut config, "h", "0.0.0.0:1".parse().unwrap()).unwrap();
        assert!(config.database.is_some() && config.cluster.is_none());
        // The stack sets only the system database: code's data goes there, unless named.
        let system = Args::parse_from(["rolld", "--system-database", "postgres://sys/roll", "--cluster-secret", "0123456789abcdef0123"]);
        let mut config = code_control::Config::local(PathBuf::from("/tmp/x"));
        system.code.apply(&mut config, "h", "0.0.0.0:1".parse().unwrap()).unwrap();
        assert_eq!(config.database.unwrap().url, "postgres://sys/roll");
        let both = Args::parse_from(["rolld", "--system-database", "postgres://sys/roll", "--code-database", "postgres://code/roll"]);
        let mut config = code_control::Config::local(PathBuf::from("/tmp/x"));
        both.code.apply(&mut config, "h", "0.0.0.0:1".parse().unwrap()).unwrap();
        assert_eq!(config.database.unwrap().url, "postgres://code/roll");
    }

    /// A sealed start (sealed.rs): 503 `sealed` on product routes until a threshold of the
    /// deployment key's shares are given, a share of another split dropping those given; then
    /// the products start with the key the shares gave.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sealed_node_starts_its_products_once_its_shares_are_given() {
        const KEY: &str = "fake-deployment-key-for-the-rolld-test-00";
        let shares = roll_keyshares::split(KEY.as_bytes(), 3, 2).unwrap();
        let others = roll_keyshares::split(b"another-fake-key-for-the-rolld-test-111", 3, 2).unwrap();
        let set = roll_secrets::unseal::Sealed::set_hex(&roll_keyshares::Share::parse(1, &shares[0]).unwrap().set);
        let home = tempfile::tempdir().unwrap();
        let (home_arg, addrs) = (home.path().display().to_string(), home.path().join("addrs.json"));
        let args = Args::parse_from(["rolld", "--home", &home_arg, "--api", "127.0.0.1:0", "--addr-file", &addrs.display().to_string(), "--products", "tasks", "--secret-key-sealed", &format!("{set}:2:{}", roll_keyshares::deployment_key_check(KEY))]);
        // Its own runtime: rolld's startup isn't a Send future.
        std::thread::spawn(move || tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(run_with(args)));
        let mut api = String::new();
        for _ in 0..400 {
            if let Ok(a) = std::fs::read(&addrs) {
                api = format!("http://{}", serde_json::from_slice::<serde_json::Value>(&a).unwrap()["api"].as_str().unwrap());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!api.is_empty(), "the sealed API didn't come up");
        // (A connection waits in the listener's backlog while the products start.)
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).build().unwrap();
        let status = async |path: &str| http.get(format!("{api}{path}")).send().await.map_or(0, |r| r.status().as_u16());
        let give = async |share: &str| -> serde_json::Value { http.post(format!("{api}/v1/secrets/unseal")).json(&serde_json::json!({ "share": share })).send().await.unwrap().json().await.unwrap() };
        let mut up = false;
        for _ in 0..400 {
            up = status("/v1/secrets/unseal").await == 200;
            if up {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(up, "the sealed API didn't come up");
        assert_eq!(status("/v1/tasks/health").await, 503);
        assert_eq!(give(&shares[0]).await["have"], 1);
        assert_eq!(status("/v1/tasks/health").await, 503, "one share of two");
        let reset = give(&others[0]).await;
        assert!(reset["have"] == 0 && reset["error"].is_string(), "{reset}");
        assert_eq!(give(&shares[1]).await["have"], 1);
        assert_eq!(give(&shares[2]).await["sealed"], false);
        let mut serving = 0;
        for _ in 0..1200 {
            serving = status("/v1/tasks/health").await;
            if serving == 200 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(serving, 200, "the products didn't start");
        let health: serde_json::Value = http.get(format!("{api}/v1/secrets/health")).send().await.unwrap().json().await.unwrap();
        assert!(health["ok"] == true && health["key"] == "shares", "{health}");
        assert_eq!(give(&shares[0]).await, serde_json::json!({ "sealed": false }));
    }
}
