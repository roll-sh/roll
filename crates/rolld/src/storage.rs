//! roll storage in rolld: the S3 API (`--s3`), the developer API (`--storage-api`) and the
//! control plane (`/v1/storage` on the API port), on every node.
//!
//! The deployment's metadata has one owner at a time, the holder of the lease `storage:meta`
//! (`s3_server::cluster`, docs/storage/architecture.md "Many nodes"). Every node binds the
//! listeners and hands each request to the owner; the owner builds the S3 server, the control
//! plane and the developer API on the store it took over, with the storage events sink into roll
//! queues and streams (`storage_events`). On a node alone (no cluster) it owns the metadata from
//! the start, as rolld always did.

use pg_storage::StorageConfig;
use s3_server::cluster::{NodeConfig, Services, StorageNode, Surface};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

use crate::Args;

/// roll storage on this node, its listeners bound.
pub struct Storage {
    pub node: Arc<StorageNode>,
    /// The gateway's cache of blobs, which this node keeps whoever owns the metadata.
    pub cache: Option<Arc<s3_server::BlobCache>>,
    listeners: Option<(tokio::net::TcpListener, tokio::net::TcpListener)>,
}

impl Storage {
    /// The S3 API's router (any node; requests run on the metadata's owner): for the edge.
    pub fn s3_router(&self) -> axum::Router {
        self.node.router(Surface::S3)
    }

    /// The control plane (`/v1/storage`) and the routes other nodes forward requests to, for
    /// the API router.
    pub fn api_routes(&self) -> axum::Router {
        self.node.control_routes().merge(self.node.internal_routes())
    }

    /// Serving the S3 API and the developer API, until either fails (once; later calls never
    /// finish).
    pub fn serve(&mut self) -> impl std::future::Future<Output = std::io::Result<()>> + Send + 'static {
        let listeners = self.listeners.take();
        let s3_router = roll_auth::from_outside(self.node.router(Surface::S3)).into_make_service_with_connect_info::<SocketAddr>();
        let api_router = roll_auth::from_outside(self.node.router(Surface::Api)).into_make_service_with_connect_info::<SocketAddr>();
        async move {
            let Some((s3, api)) = listeners else { return std::future::pending().await };
            tokio::select! {
                r = axum::serve(s3, s3_router) => r,
                r = axum::serve(api, api_router) => r,
            }
        }
    }

    /// Commit pending metadata and usage before exiting.
    pub async fn shutdown(&self) {
        self.node.shutdown().await;
    }
}

/// rolld's storage flags (taken before the other products consume theirs).
pub struct StorageOpts {
    s3: SocketAddr,
    public_host: String,
    node: String,
    s3_domain: Option<String>,
    s3_website_domain: Option<String>,
    s3_block_public_access: bool,
    s3_storage_class: Option<String>,
    s3_internal_cidrs: Option<String>,
    s3_kms: Option<bool>,
    s3_sse_s3_at_rest: Option<bool>,
    s3_access_key: Option<String>,
    s3_secret_key: Option<String>,
    s3_notify_aws: bool,
    s3_notify_aws_endpoint: Option<String>,
    s3_notify_aws_endpoints: Option<String>,
    s3_replication_metrics_cloudwatch: bool,
    s3_public_endpoint: Option<String>,
    storage_api: SocketAddr,
    storage_api_public_url: Option<String>,
    s3_saml_audiences: Option<String>,
    s3_webhook_allow_private: bool,
    s3_cache_memory: String,
    s3_cache_disk: String,
    s3_cache_dir: Option<PathBuf>,
    s3_cache_max_object: String,
    s3_cache_kms: bool,
    cdn_origin_secret: Option<String>,
    cdn_cloudflare_api: String,
}

impl From<&Args> for StorageOpts {
    fn from(a: &Args) -> Self {
        Self {
            s3: a.s3,
            public_host: a.public_host.clone(),
            node: a.node.clone(),
            s3_domain: a.s3_domain.clone(),
            s3_website_domain: a.s3_website_domain.clone(),
            s3_block_public_access: a.s3_block_public_access,
            s3_storage_class: a.s3_storage_class.clone(),
            s3_internal_cidrs: a.s3_internal_cidrs.clone(),
            s3_kms: a.s3_kms,
            s3_sse_s3_at_rest: a.s3_sse_s3_at_rest,
            s3_access_key: a.s3_access_key.clone(),
            s3_secret_key: a.s3_secret_key.clone(),
            s3_notify_aws: a.s3_notify_aws,
            s3_notify_aws_endpoint: a.s3_notify_aws_endpoint.clone(),
            s3_notify_aws_endpoints: a.s3_notify_aws_endpoints.clone(),
            s3_replication_metrics_cloudwatch: a.s3_replication_metrics_cloudwatch,
            s3_public_endpoint: a.s3_public_endpoint.clone(),
            storage_api: a.storage_api,
            storage_api_public_url: a.storage_api_public_url.clone(),
            s3_saml_audiences: a.s3_saml_audiences.clone(),
            s3_webhook_allow_private: a.s3_webhook_allow_private,
            s3_cache_memory: a.s3_cache_memory.clone(),
            s3_cache_disk: a.s3_cache_disk.clone(),
            s3_cache_dir: a.s3_cache_dir.clone(),
            s3_cache_max_object: a.s3_cache_max_object.clone(),
            s3_cache_kms: a.s3_cache_kms,
            cdn_origin_secret: a.cdn_origin_secret.clone().filter(|s| !s.is_empty()),
            cdn_cloudflare_api: a.cdn_cloudflare_api.clone(),
        }
    }
}


/// Bind storage's listeners and take part in serving it on `cluster`: on a node alone, the
/// store is open when this returns (and an error opening it fails startup); in a cluster it opens
/// whenever this node gets the metadata's lease. `sink`: storage events into roll queues and
/// streams.
pub async fn start(args: &StorageOpts, home: &Path, storage: &StorageConfig, cluster: Arc<roll_cluster::Cluster>, sink: Arc<dyn s3_server::EventSink>, credentials: Arc<dyn s3_server::TargetCredentials>) -> anyhow::Result<Storage> {
    let single = cluster.backend_name() == "memory";
    if !single && matches!(storage, StorageConfig::Local(_)) {
        anyhow::bail!("a storage cluster needs S3 (--s3-bucket): a local directory isn't shared between nodes");
    }
    let class = args.s3_storage_class.clone().or_else(|| match storage {
        StorageConfig::S3 { endpoint: None, .. } => Some("INTELLIGENT_TIERING".into()),
        StorageConfig::S3 { endpoint: Some(_), .. } => Some("STANDARD".into()),
        StorageConfig::Local(_) => None,
    });
    let class = class.filter(|_| matches!(storage, StorageConfig::S3 { .. }));
    // Bind first: a node that can't serve shouldn't take over the metadata log.
    let listener = crate::listen::bind(args.s3)?;
    let api_listener = crate::listen::bind(args.storage_api)?;
    let backend = s3_store::from_config(storage, class.as_deref()).await?;
    let mut scfg = s3_server::Config {
        virtual_host_domain: args.s3_domain.clone(),
        website_domain: args.s3_website_domain.clone(),
        spool_dir: home.join("storage").join("spool"),
        ..Default::default()
    };
    scfg.notify.aws = args.s3_notify_aws;
    if args.s3_replication_metrics_cloudwatch {
        scfg.notify.replication_metrics_interval = Some(std::time::Duration::from_secs(60));
    }
    scfg.notify.webhook_allow_private = args.s3_webhook_allow_private;
    let size = |name: &str, v: &str| s3_server::cache::parse_size(v).map_err(|e| anyhow::anyhow!("{name}: {e}"));
    scfg.cache = s3_server::CacheConfig {
        memory_bytes: size("ROLL_S3_CACHE_MEMORY", &args.s3_cache_memory)?,
        disk_bytes: size("ROLL_S3_CACHE_DISK", &args.s3_cache_disk)?,
        dir: Some(args.s3_cache_dir.clone().unwrap_or_else(|| home.join("storage").join("cache"))),
        max_object_bytes: size("ROLL_S3_CACHE_MAX_OBJECT", &args.s3_cache_max_object)?,
        kms: args.s3_cache_kms,
        ..Default::default()
    };
    scfg.cdn.origin_secret = args.cdn_origin_secret.clone();
    scfg.cdn.cloudflare_api = args.cdn_cloudflare_api.clone();
    scfg.notify.aws_endpoint = args.s3_notify_aws_endpoint.clone().filter(|e| !e.is_empty());
    for pair in args.s3_notify_aws_endpoints.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (service, url) = pair.split_once('=').ok_or_else(|| anyhow::anyhow!("ROLL_S3_NOTIFY_AWS_ENDPOINTS: {pair} isn't <service>=<url>"))?;
        scfg.notify.aws_endpoints.insert(service.trim().to_string(), url.trim().to_string());
    }
    scfg.public_endpoint = Some(args.s3_public_endpoint.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.s3.port())));
    scfg.torrent_announce = std::env::var("ROLL_S3_TORRENT_ANNOUNCE").ok().filter(|a| !a.trim().is_empty());
    scfg.saml_audiences = args.s3_saml_audiences.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|a| !a.is_empty()).map(str::to_string).collect();
    let mut cfg = s3_store::StoreConfig::new(home.join("storage"));
    // Log entries name their writer: the cluster's node id when there's more than one.
    cfg.node = if single { args.node.clone() } else { cluster.node_id().to_string() };
    cfg.block_public_access = args.s3_block_public_access;
    cfg.region = scfg.region.clone();
    cfg.kms = args.s3_kms;
    cfg.sse_s3_at_rest = args.s3_sse_s3_at_rest;
    if let Some(d) = std::env::var("ROLL_S3_DERIVED_EXPIRY_DAYS").ok().filter(|v| !v.trim().is_empty()) {
        cfg.derived_expiry_days = d.trim().parse().map_err(|_| anyhow::anyhow!("ROLL_S3_DERIVED_EXPIRY_DAYS: {d} isn't a number of days"))?;
    }
    if let Some(n) = std::env::var("ROLL_S3_IMAGE_CONCURRENCY").ok().filter(|v| !v.trim().is_empty()) {
        scfg.image_concurrency = n.trim().parse::<usize>().ok().filter(|n| *n > 0).ok_or_else(|| anyhow::anyhow!("ROLL_S3_IMAGE_CONCURRENCY: {n} isn't a positive number"))?;
    }
    std::fs::create_dir_all(&scfg.spool_dir)?;
    if let Some(c) = &args.s3_internal_cidrs {
        scfg.internal_cidrs = s3_server::parse_cidrs(c)?;
    }
    // The public endpoint (the edge's S3 host behind it), else this node's listener.
    let endpoint = args.s3_public_endpoint.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.s3.port()));
    let ccfg = s3_control::ControlConfig { endpoint, region: scfg.region.clone(), virtual_host_domain: args.s3_domain.clone(), website_domain: args.s3_website_domain.clone(), storage_class: class, pricing: Default::default() };
    let api_url = args.storage_api_public_url.clone().unwrap_or_else(|| format!("http://{}:{}{}", args.public_host, args.storage_api.port(), s3_api::PREFIX));
    let api_cfg = s3_api::Config { public_url: args.storage_api_public_url.clone(), spool_dir: scfg.spool_dir.clone(), ..Default::default() };
    // One hot-object cache for every store this node opens: it's keyed by blob.
    let cache = s3_server::Server::cache(&scfg);
    let kept = cache.clone();
    let admin = args.s3_access_key.clone().zip(args.s3_secret_key.clone());
    let url = api_url.clone();
    let open: s3_server::cluster::Open = Arc::new(move |store: Arc<s3_store::Store>| {
        let (scfg, ccfg, api_cfg, cache, admin, sink, credentials, url) = (scfg.clone(), ccfg.clone(), api_cfg.clone(), cache.clone(), admin.clone(), sink.clone(), credentials.clone(), url.clone());
        Box::pin(async move {
            if let Some((id, secret)) = &admin {
                store.ensure_key(id, secret, "ROLL_S3_ACCESS_KEY").await?;
            }
            let control = s3_control::Control::new(store.clone(), ccfg).await?;
            let server = s3_server::Server::with_cache(store, scfg, cache);
            server.notifier.set_sink(sink);
            server.notifier.set_target_credentials(credentials);
            control.set_server(server.clone());
            control.set_api_endpoint(url);
            let api = s3_api::Api::new(server.clone(), api_cfg);
            Ok(Services { s3: s3_server::router(server), api: Some(s3_api::router(api)), control: Some(s3_control::api::router(control)) })
        })
    });
    let mut ncfg = NodeConfig::new(cfg);
    ncfg.single = single;
    let node = StorageNode::start(cluster, backend.clone(), ncfg, open).await?;
    info!(s3 = %args.s3, api = %args.storage_api, url = api_url, storage = %backend.describe(), single, "storage (S3 API and developer API) listening");
    Ok(Storage { node, cache: kept, listeners: Some((listener, api_listener)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    const OPERATOR: &str = "operator-token-0123456789abcdef-0123";
    const ADMIN: &str = "rls_root";
    const SECRET: &[u8] = b"0123456789abcdef0123";

    /// One admin, signed in.
    struct Root;

    impl roll_auth::Sessions for Root {
        fn cookie(&self) -> &str {
            "roll_session"
        }
        fn resolve<'a>(&'a self, token: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
            let p = (token == ADMIN).then(|| roll_auth::Session::Full(roll_auth::SignedIn { user: "usr_root".into(), handle: "root".into(), admin: true, code_owner: None, fresh_until: i64::MAX, session: "ses_1".into() }));
            Box::pin(async move { Ok(p) })
        }
    }

    struct Node {
        id: &'static str,
        cluster: Arc<Cluster>,
        storage: Arc<StorageNode>,
        url: String,
    }

    /// A node as rolld makes it: storage's control plane and the routes nodes forward to, behind the
    /// gate, on one metadata log and one set of rules.
    async fn node(leases: &MemoryStore, id: &'static str, backend: Arc<dyn s3_store::Backend>, access: Arc<roll_access::Access>, dir: &Path) -> Node {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (l, u) = (leases.clone(), url.clone());
        let cluster = tokio::task::spawn_blocking(move || Cluster::join(Box::new(Memory::new(l)), ClusterConfig::for_tests(id, u, SECRET)).unwrap()).await.unwrap();
        let mut cfg = s3_store::StoreConfig::new(dir.join(id)).manual();
        cfg.node = id.into();
        cfg.commit_ms = 2;
        let mut ncfg = NodeConfig::new(cfg);
        ncfg.follow_every = Duration::from_millis(50);
        let spool = dir.to_path_buf();
        let open: s3_server::cluster::Open = Arc::new(move |store: Arc<s3_store::Store>| {
            let spool_dir = spool.clone();
            Box::pin(async move {
                let control = s3_control::Control::new(store.clone(), s3_control::ControlConfig::local("http://127.0.0.1:1")).await?;
                let server = s3_server::Server::new(store, s3_server::Config { spool_dir, ..Default::default() });
                control.set_server(server.clone());
                Ok(Services { s3: s3_server::router(server), api: None, control: Some(s3_control::api::router(control)) })
            })
        });
        let storage = StorageNode::start(cluster.clone(), backend, ncfg, open).await.unwrap();
        let rules = vec![roll_auth::Rule { route: "/internal", access: roll_auth::Access::Product("signed hops") }];
        let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), rules, Arc::new(Root), roll_auth::Origins::Local, "http://localhost:3000");
        gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())));
        let app = storage.control_routes().merge(storage.internal_routes()).merge(roll_access::api::router(access)).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check)).merge(cluster.router());
        tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap() });
        Node { id, cluster, storage, url }
    }

    impl Node {
        async fn call(&self, admin: bool, method: reqwest::Method, path: &str, body: Value) -> (u16, Value) {
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let req = http.request(method, format!("{}{path}", self.url)).json(&body);
            let req = match admin {
                true => req.header("cookie", format!("roll_session={ADMIN}")).header("x-roll-csrf", roll_auth::csrf_token(ADMIN)),
                false => req.bearer_auth(OPERATOR),
            };
            let resp = req.send().await.unwrap();
            (resp.status().as_u16(), resp.json().await.unwrap_or(Value::Null))
        }
    }

    /// What the policy keeps from everyone, an admin included, holds for the bucket a setting sends
    /// into on whichever node the admin comes in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_guardrail_on_the_second_bucket_holds_on_every_node() {
        use reqwest::Method;
        let dir = tempfile::tempdir().unwrap();
        let backend = s3_store::test_backend("rolld-second-bucket").await;
        let db = code_sql::Db::open_sqlite(&dir.path().join("access.db"), code_sql::SqliteOptions { readers: 1, cache_kib: 2048 }).unwrap();
        let access = roll_access::Access::with_db(db, roll_access::Config::default(), roll_access::Resolvers::default()).unwrap();
        let leases = MemoryStore::new();
        let mut nodes = Vec::new();
        for id in ["a", "b"] {
            nodes.push(node(&leases, id, backend.clone(), access.clone(), dir.path()).await);
        }
        // Settled: the metadata is where placement wants it, so it doesn't move during the test.
        let until = Instant::now() + Duration::from_secs(20);
        let (owner, away) = loop {
            let at = nodes.iter().position(|n| n.storage.status().owner);
            if let Some(i) = at
                && nodes.iter().all(|n| n.cluster.nodes().len() == 2 && n.cluster.preferred(s3_server::cluster::KEY).is_some_and(|p| p.id == nodes[i].id))
            {
                break (&nodes[i], &nodes[1 - i]);
            }
            assert!(Instant::now() < until, "nobody owns the metadata");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };

        // What another node's gate let in says so, and the owner asks for it.
        let hop = async |set: fn(&mut axum::http::Extensions)| {
            let mut req = axum::http::Request::get("/internal/storage/control").header("x-roll-storage-uri", "/v1/storage").body(axum::body::Body::empty()).unwrap();
            set(req.extensions_mut());
            away.cluster.forward(&owner.cluster.node(), req, 0).await.status().as_u16()
        };
        assert_eq!(hop(|e| _ = e.insert(roll_cluster::Door("/internal/storage/control"))).await, 401);
        assert_eq!(hop(|e| _ = e.insert(roll_cluster::FromOutside)).await, 404);
        assert_eq!(away.call(true, Method::GET, "/v1/storage", Value::Null).await.0, 200);
        // A node of the release before can't say it, and what it sends still gets there, also by way of a third.
        for to in [owner, away] {
            use roll_crypto::hmac::{Hmac, Mac};
            let (path, at) = ("/internal/storage/control", code_sql::now_ms());
            let mut mac = <Hmac<roll_crypto::sha2::Sha256> as Mac>::new_from_slice(SECRET).unwrap();
            mac.update(format!("roll-code-sig-v1\nbefore\n{at}\nGET\n{path}\n1\n").as_bytes());
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let req = http.get(format!("{}{path}", to.url)).header("x-roll-storage-uri", "/v1/storage").header("x-roll-code-node", "before").header("x-roll-code-hop", "1");
            let r = req.header("x-roll-code-ts", at).header("x-roll-code-sig", mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>()).send().await.unwrap();
            assert_eq!(r.status(), 200, "by {}", to.id);
        }

        for b in ["logs", "media", "copies"] {
            assert_eq!(away.call(false, Method::POST, "/v1/storage/buckets", json!({ "name": b })).await.0, 200);
            assert_eq!(away.call(false, Method::PATCH, &format!("/v1/storage/buckets/{b}"), json!({ "versioning": "Enabled" })).await.0, 200);
        }
        let never = json!({ "never": [{ "product": "storage", "resources": [{ "id": "media" }], "actions": ["admin"] }] });
        assert_eq!(away.call(false, Method::PUT, "/v1/access/policy", never).await.0, 200);
        let to = |b: &str| json!({ "replication": { "rules": [{ "destination": b }] } });
        for n in [away, owner] {
            let (s, v) = n.call(true, Method::PATCH, "/v1/storage/buckets/logs", to("media")).await;
            assert_eq!(s, 400, "node {}: {v}", n.id);
            assert!(v["error"].as_str().unwrap().contains("you aren't allowed it"), "node {}: {v}", n.id);
            let (s, v) = n.call(true, Method::PATCH, "/v1/storage/buckets/logs", to("copies")).await;
            assert_eq!(s, 200, "node {}: {v}", n.id);
        }
        assert_eq!(away.call(false, Method::PATCH, "/v1/storage/buckets/logs", to("media")).await.0, 200, "the operator's own token");
    }
}
