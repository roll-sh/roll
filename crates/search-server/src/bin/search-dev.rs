//! `search-dev`: one roll search cluster on a port, without authentication, for local
//! development and the YAML REST test runner.
//!
//! ```text
//! search-dev --listen 127.0.0.1:59200 [--cluster dev] [--dialect elasticsearch|opensearch]
//!            [--data-dir .roll/search-dev [--s3-bucket b [--s3-endpoint url] [--s3-prefix p]]]
//!            [--tls-cert cert.pem --tls-key key.pem]
//!            [-E node.attr.rack=r1 ...] [--test-features] [--yaml-test-cluster]
//!            [--tenants N] [--stats-file node-stats.jsonl]
//! ```
//!
//! `--tenants N` serves N clusters instead, `t1`…`tN`, each behind Basic auth (user and password
//! `t<i>`) and a payer of its own, under rolld's node limits: several tenants on one node
//! (docs/benchmarks/search.md, "Several tenants").
//!
//! `--yaml-test-cluster` sets up the node like the clusters Elasticsearch's YAML REST suites run
//! against (`node.attr.testattr=test`, `node.processors=2`, `path.repo` in the temp directory, test
//! features published).
//!
//! Without `--data-dir` the cluster lives in memory; with it, the cluster (metadata and
//! documents) is kept through `search-store` in that directory (objects under `objects/`, or in
//! S3 with `--s3-bucket`; the WAL and the local cache under `cache/`): every acknowledged write survives a restart or a
//! crash (`kill -9`). `--idle-unload <s>` (or `--idle-unload-ms`) unloads the cluster when idle (it wakes on the next
//! request); `--sync-objects` acknowledges writes once they are in object storage. SIGINT and
//! SIGTERM stop gracefully: requests in flight finish, the cluster is flushed. SIGUSR1 logs the
//! requests served and the CPU charged to them since the last SIGUSR1 (metering's figures).

use clap::Parser;
use search_es::Dialect;
use std::time::Duration;

/// `Counting` keeps each Painless execution's memory account, as in rolld.
#[global_allocator]
static GLOBAL: search_painless::Counting<mimalloc::MiMalloc> = search_painless::Counting(mimalloc::MiMalloc);
use search_server::{ClusterSpec, ListenOptions, MemoryStores, Node, NodeConfig, StaticCatalog};
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(name = "search-dev", about = "Serve one roll search cluster without authentication")]
struct Args {
    /// Address to listen on.
    #[arg(long, default_value = "127.0.0.1:59200")]
    listen: String,
    /// Cluster name (`GET /` `cluster_name`).
    #[arg(long, default_value = "roll-search")]
    cluster: String,
    /// Node name (`GET /` `name`).
    #[arg(long, default_value = "roll-search-dev")]
    node_name: String,
    /// REST dialect: elasticsearch or opensearch.
    #[arg(long, default_value = "elasticsearch")]
    dialect: String,
    /// `action.destructive_requires_name` default: Elasticsearch's test clusters (which the
    /// YAML suites target) allow wildcard deletes, so the dev server does too unless asked.
    #[arg(long, default_value_t = false)]
    destructive_requires_name: bool,
    /// Keep the cluster on disk (through `search-store`) instead of in memory.
    #[arg(long)]
    data_dir: Option<std::path::PathBuf>,
    /// A node setting, `key=value` (Elasticsearch's `-E`): `node.attr.*`, `node.processors`.
    #[arg(short = 'E', value_name = "KEY=VALUE")]
    setting: Vec<String>,
    /// Publish Elasticsearch's test cluster features (`-Dtests.testfeatures.enabled=true`).
    #[arg(long)]
    test_features: bool,
    /// Configure the node like Elasticsearch's YAML REST test clusters.
    #[arg(long)]
    yaml_test_cluster: bool,
    /// Unload the cluster after this many idle seconds (with `--data-dir`; 0: never).
    #[arg(long, default_value_t = 0)]
    idle_unload: u64,
    /// Like `--idle-unload`, in milliseconds (stress tests: wake fidelity under constant
    /// unloads); overrides it.
    #[arg(long)]
    idle_unload_ms: Option<u64>,
    /// Acknowledge writes once the WAL is in object storage instead of on local disk.
    #[arg(long)]
    sync_objects: bool,
    /// Keep the objects in this S3 bucket (or one of an S3-compatible endpoint) instead of
    /// `<data-dir>/objects`; credentials come from the usual AWS environment variables.
    /// `--data-dir` still holds the local cache and the WAL.
    #[arg(long, requires = "data_dir")]
    s3_bucket: Option<String>,
    /// S3 endpoint URL (MinIO, R2, …).
    #[arg(long, requires = "s3_bucket")]
    s3_endpoint: Option<String>,
    /// Key prefix inside the bucket.
    #[arg(long, requires = "s3_bucket")]
    s3_prefix: Option<String>,
    /// S3 region (default: the AWS environment's).
    #[arg(long, requires = "s3_bucket")]
    s3_region: Option<String>,
    /// Run the `.multilingual-e5-small-elasticsearch` inference endpoint on this machine, with
    /// the model's files (`model.safetensors`, `tokenizer.json` of the pinned revision) from
    /// this directory (no fetching).
    #[arg(long)]
    embed_dir: Option<std::path::PathBuf>,
    /// Embedding worker threads (0: a third of the CPUs, or of `--embed-cpus`).
    #[arg(long, default_value_t = 0)]
    embed_workers: usize,
    /// CPUs the embedding workers are pinned to (`0-5,18-23`).
    #[arg(long, default_value = "")]
    embed_cpus: String,
    /// Extra merge threads lent to shards beyond each merging shard's own (default: half the
    /// processors; 0: one merge thread per shard).
    #[arg(long)]
    merge_threads: Option<usize>,
    /// Serve this many clusters, `t1`…`tN`, each with the Basic user and password `t<i>` and a
    /// payer of its own, under rolld's node limits: `2 × cores` requests running node-wide (writes
    /// on a quarter of them, two at least), each cluster's `write` pool running all but one of
    /// those, and its pools sized as for one processor. 0: one cluster (`--cluster`), no
    /// authentication, no node-wide cap.
    #[arg(long, default_value_t = 0)]
    tenants: usize,
    /// Append the node's merge budget, running slots and each cluster's metered CPU as a JSON
    /// line to this file every second (benchmarks).
    #[arg(long)]
    stats_file: Option<std::path::PathBuf>,
    /// PEM certificate chain for HTTPS.
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<std::path::PathBuf>,
    /// PEM private key for HTTPS.
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<std::path::PathBuf>,
}

fn main() -> anyhow::Result<()> {
    // Hand freed memory back at once, keep THP from inflating a sparse heap, and collect a
    // worker's heap when it parks, so an unloaded cluster's memory leaves the process.
    search_server::process::tune_memory();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().on_thread_park(search_server::process::on_thread_park).build()?;
    // Tokio's default worker count.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    search_server::process::start_purge_governor(rt.handle().clone(), workers);
    rt.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let args = Args::parse();
    let dialect = match args.dialect.as_str() {
        "elasticsearch" => Dialect::Elasticsearch,
        "opensearch" => Dialect::OpenSearch,
        other => anyhow::bail!("unknown dialect [{other}], expected elasticsearch or opensearch"),
    };
    let catalog = Arc::new(StaticCatalog::new());
    let tenants = args.tenants;
    if tenants == 0 {
        let mut spec = ClusterSpec::new(args.cluster.clone());
        spec.dialect = dialect;
        spec.max_in_flight = 256;
        spec.destructive_requires_name = args.destructive_requires_name;
        catalog.insert(spec);
    }
    for i in 1..=tenants {
        let name = format!("t{i}");
        let mut spec = ClusterSpec::new(name.clone()).with_password(name.clone());
        spec.dialect = dialect;
        spec.destructive_requires_name = args.destructive_requires_name;
        spec.owner = Some(name.clone());
        spec.payer = Some(name);
        catalog.insert(spec);
    }
    let mut node_settings = Vec::new();
    if args.yaml_test_cluster {
        node_settings.push(("node.attr.testattr".to_string(), "test".to_string()));
        node_settings.push(("node.processors".to_string(), "2".to_string()));
        // Elasticsearch's test clusters register a temporary directory as `path.repo`.
        node_settings.push(("path.repo".to_string(), std::env::temp_dir().join("roll-search-repo").to_string_lossy().into_owned()));
        // Like Elasticsearch's test clusters: reindex from remote may target this node, which
        // advertises its real port.
        node_settings.push(("reindex.remote.whitelist".to_string(), "127.0.0.1:*".to_string()));
        node_settings.push((search_es::api::remote::ALLOW_PRIVATE.to_string(), "true".to_string()));
        // The file-realm superuser Elasticsearch's test clusters define (some tests log in as it).
        node_settings.push(("roll.security.file_users".to_string(), "x_pack_rest_user:x-pack-test-password:superuser".to_string()));
        // The services of Elasticsearch's `inference-service-test` plugin, which its test clusters load.
        node_settings.push(("roll.inference.test_services".to_string(), "true".to_string()));
        if let Some((_, port)) = args.listen.rsplit_once(':') {
            node_settings.push(("http.publish_port".to_string(), port.to_string()));
        }
    }
    for s in &args.setting {
        let Some((k, v)) = s.split_once('=') else { anyhow::bail!("setting [{s}] must be key=value") };
        if k == "node.processors" && !v.parse::<f64>().is_ok_and(|p| p > 0.0 && p.is_finite()) {
            anyhow::bail!("Failed to parse value [{v}] for setting [node.processors]");
        }
        node_settings.push((k.trim().to_string(), v.trim().to_string()));
    }
    // `http.max_content_length` sizes the node's body limit, as on Elasticsearch.
    let max_body_bytes = match node_settings.iter().rev().find(|(k, _)| k == "http.max_content_length") {
        Some((_, v)) => match search_es::units::ByteSize::parse(v, "http.max_content_length") {
            Ok(b) if b.bytes() >= 0 => b.bytes() as usize,
            _ => anyhow::bail!("failed to parse value [{v}] for setting [http.max_content_length]"),
        },
        None => search_server::node::DEFAULT_MAX_BODY,
    };
    search_es::search::check_max_time(&node_settings)?;
    let cfg = NodeConfig {
        max_body_bytes,
        node_name: args.node_name,
        default_cluster: (tenants == 0).then(|| args.cluster.clone()),
        idle_unload: Some(args.idle_unload_ms.map_or(Duration::from_secs(args.idle_unload), Duration::from_millis))
            .filter(|d| !d.is_zero() && args.data_dir.is_some()),
        // One tenant: no node-wide cap beyond the cluster's own. Several: rolld's (`2 × cores`).
        max_running: if tenants == 0 { usize::MAX } else { 0 },
        node_settings,
        test_features: args.test_features || args.yaml_test_cluster,
        // One tenant: the host's numbers are its own. Several: as on rolld, where a cluster's
        // pools report one processor (`write` runs all but one of the node's write slots).
        host_metrics: tenants == 0,
        // As rolld does: stored secrets sealed under ROLL_SECRET_KEY when it's set.
        sealer: std::env::var("ROLL_SECRET_KEY").ok().and_then(|k| search_es::seal::Sealer::from_secret(&k)),
        embedder: match &args.embed_dir {
            Some(dir) => {
                let mut e = search_server::embed::EmbedConfig::new(search_server::embed::ModelSource::Dir(dir.clone()), dir.clone());
                e.workers = args.embed_workers;
                e.cpus = search_server::embed::parse_cpus(&args.embed_cpus)?;
                Some(search_server::embed::EmbedPool::new(e))
            }
            None => None,
        },
        // The dev server (and the YAML suites run against it) keeps secrets as given without a key.
        unsealed_secrets: true,
        merge_threads: args.merge_threads,
        ..NodeConfig::default()
    };
    let stores: Arc<dyn search_server::StoreProvider> = match &args.data_dir {
        Some(dir) => {
            let storage = match &args.s3_bucket {
                Some(bucket) => search_store::StorageConfig::S3 {
                    bucket: bucket.clone(),
                    region: args.s3_region.clone(),
                    endpoint: args.s3_endpoint.clone(),
                    prefix: args.s3_prefix.clone(),
                },
                None => search_store::StorageConfig::Local(dir.join("objects")),
            };
            let objects = search_store::Objects::new(&storage)?;
            let mut scfg = search_store::StoreConfig { verify: Some(search_server::persist::segment_verifier()), ..Default::default() };
            scfg.wal.sync_objects = args.sync_objects;
            let store = search_store::Store::open(objects, dir.join("cache"), scfg).await?;
            Arc::new(search_server::ObjectStores::new(store))
        }
        None => Arc::new(MemoryStores::new()),
    };
    let node = Node::new(catalog, stores, cfg);
    let mut opts = ListenOptions::default();
    if let (Some(c), Some(k)) = (&args.tls_cert, &args.tls_key) {
        opts.tls = Some(search_server::net::tls_acceptor(&std::fs::read(c)?, &std::fs::read(k)?)?);
    }
    let listener = tokio::net::TcpListener::bind(&args.listen).await?;
    tracing::info!(addr = %listener.local_addr()?, cluster = args.cluster, persistent = args.data_dir.is_some(), "roll search (dev) listening");
    if let Some(path) = &args.stats_file {
        search_index::search::pool::count_waits();
        tokio::spawn(write_stats(node.clone(), path.clone()));
    }
    let shutdown = search_server::Shutdown::new();
    let server = tokio::spawn(search_server::serve_until(listener, node.clone(), opts, shutdown.clone()));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // SIGUSR1 logs what metering would bill since the last time (and stopping logs the rest):
    // requests and the CPU charged to them (docs/search/README.md, "Metering and pricing"), to
    // read against the process's own CPU time.
    let mut usr1 = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
    let metered = |node: &Node| {
        let requests: u64 = node.take_request_counts().iter().map(|(_, n)| n).sum();
        let cpu: Duration = node.take_request_cpu().iter().map(|(_, d)| *d).sum();
        tracing::info!(requests, request_cpu_us = cpu.as_micros() as u64, "metered");
    };
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = term.recv() => break,
            _ = usr1.recv() => metered(&node),
        }
    }
    metered(&node);
    tracing::info!("shutting down");
    shutdown.trigger();
    let _ = tokio::time::timeout(Duration::from_secs(30), server).await;
    node.shutdown(Duration::from_secs(30)).await
}

/// `--stats-file`: one JSON line a second with the node's merge budget (the most it held at any
/// of the second's 100 ms checks: pool threads lent, shards merging and waiting, bytes reserved),
/// its running slots, each cluster's metered CPU so far (it takes what SIGUSR1 would log), and
/// the search pool's queue time by job kind since the start (`search_index::search::pool::waits`).
async fn write_stats(node: Arc<Node>, path: std::path::PathBuf) {
    use std::io::Write;
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        tracing::warn!(path = %path.display(), "can't open the stats file");
        return;
    };
    let mut cpu_us: std::collections::BTreeMap<String, u64> = Default::default();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut peak = [0usize; 5];
    for n in 1u64.. {
        tick.tick().await;
        let m = node.merge_budget();
        for (p, v) in peak.iter_mut().zip([m.lent(), m.merging(), m.reserved(), m.waiting(), m.forcing()]) {
            *p = (*p).max(v);
        }
        if n % 10 != 0 {
            continue;
        }
        for (cluster, d) in node.take_request_cpu() {
            *cpu_us.entry(cluster).or_default() += d.as_micros() as u64;
        }
        let l = m.limits();
        let slots = |s: Option<&Arc<search_server::limits::FairScheduler>>| s.map(|s| serde_json::json!({"running": s.running(), "waiting": s.waiting(), "capacity": s.capacity()}));
        let [lent, merging, reserved, waiting, forcing] = std::mem::take(&mut peak);
        let line = serde_json::json!({
            "t": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()),
            "merge": {"lent": lent, "merging": merging, "reserved": reserved, "waiting": waiting, "forcing": forcing,
                      "pool": l.pool, "own": l.own, "per_shard": l.per_shard, "memory": l.memory},
            "slots": slots(node.scheduler()),
            "write_slots": slots(node.write_scheduler()),
            "cpu_us": cpu_us,
            "pool": pool_waits(),
        });
        if writeln!(f, "{line}").is_err() {
            return;
        }
    }
}

/// The search pool's queue-time counters by kind: jobs, total wait, the wait buckets (log2 µs,
/// trailing zeros cut), fan-outs and the indices their calling thread ran itself.
fn pool_waits() -> serde_json::Value {
    let mut m = serde_json::Map::new();
    for (k, w) in search_index::search::pool::waits() {
        let used = w.buckets.iter().rposition(|&n| n > 0).map_or(0, |i| i + 1);
        m.insert(
            k.name().into(),
            serde_json::json!({"jobs": w.jobs, "wait_ns": w.wait_ns, "buckets": &w.buckets[..used],
                               "calls": w.calls, "indices": w.indices, "inline": w.inline}),
        );
    }
    serde_json::Value::Object(m)
}
