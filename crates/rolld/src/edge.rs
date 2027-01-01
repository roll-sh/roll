//! roll cloud's edge in rolld (`ROLL_EDGE=1`; docs/cloud/README.md, "The edge"): the public
//! listeners, with TLS, SNI and Host routing and the NLB's PROXY protocol, in front of the
//! products this process runs. Without `ROLL_EDGE` nothing here runs and rolld is as it was.
//!
//! - HTTPS (8443, the NLB's 443) routes by Host (`roll_edge::http`).
//! - 5432, 6379, 9092, 9042, 5671, 8883, 61614 and 5551 end TLS and hand the stream, the client's
//!   address and the server name to the product's own connection handler.
//! - Certificates come from object storage (`system/certs/`, issued over ACME by whichever node
//!   holds the `acme` singleton), or from `ROLL_EDGE_CERT_DIR` (dev mode: a self-signed one is
//!   written there if it's empty).
//! - roll apps' custom domains (`ROLL_APPS_TLS`): `acme` orders one certificate per active
//!   domain over HTTP-01, answered on the plain-HTTP listener (`ROLL_EDGE_HTTP`), from the list
//!   `crate::apps` adapts (`roll_edge::domains`); `cloudflare` serves the fallback origin's
//!   certificate to Cloudflare's connections for custom hostnames (`roll_edge::saas`).
//! - `GET /healthz` joins the internal API; on SIGTERM the stop runs in `roll_edge::drain`'s order
//!   around the products' drains (`stopping`).
//! - The splice hop's owner side (`splice_routes`) is on every cluster node, edge or not.

use crate::Args;
use crate::apps::AppsTls;
use axum::http::{HeaderMap, Uri, header};
use pg_storage::StorageConfig;
use roll_edge::certs::{CertManager, Singleton};
use roll_edge::http::{HttpsConfig, Routes, Target, Upstream};
use roll_edge::leaving::Ends;
use roll_edge::listener::{self, ListenOptions};
use roll_edge::{CertStore, Drain, Host, Hostnames};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tracing::{info, warn};

#[derive(clap::Args, Clone)]
pub struct EdgeArgs {
    /// Serve the public listeners: TLS, SNI and Host routing, PROXY protocol (roll cloud).
    #[arg(long = "edge", env = "ROLL_EDGE", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub enabled: bool,
    /// The product's domain: `<id>.pg.<domain>`, `api.<domain>`, …
    #[arg(long = "edge-domain", env = "ROLL_EDGE_DOMAIN", default_value = "roll.sh")]
    pub domain: String,
    /// The user-content domain: the S3 API, public buckets, previews.
    #[arg(long = "edge-site-domain", env = "ROLL_EDGE_SITE_DOMAIN", default_value = "roll.site")]
    pub site_domain: String,
    /// This node's region: directly connected names carry it (`<id>.pg.<region>.<domain>`), and
    /// only this region's are routed.
    #[arg(long = "edge-region", env = "ROLL_EDGE_REGION", default_value = "us-east-1")]
    pub region: String,
    /// Every connection starts with a PROXY protocol header (behind the NLB).
    #[arg(long = "edge-proxy-protocol", env = "ROLL_EDGE_PROXY_PROTOCOL", value_parser = clap::builder::BoolishValueParser::new(), default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub proxy_protocol: bool,
    #[arg(long = "edge-https", env = "ROLL_EDGE_HTTPS", default_value = "0.0.0.0:8443")]
    pub https_listen: SocketAddr,
    /// Plain HTTP (port 80 on a node alone): ACME HTTP-01 answers for custom domains
    /// (`ROLL_APPS_TLS=acme`) and a redirect to HTTPS for everything else. Unset: not served.
    #[arg(long = "edge-http", env = "ROLL_EDGE_HTTP")]
    pub http_listen: Option<SocketAddr>,
    #[arg(long = "edge-pg", env = "ROLL_EDGE_PG", default_value = "0.0.0.0:5432")]
    pub pg_listen: SocketAddr,
    #[arg(long = "edge-redis", env = "ROLL_EDGE_REDIS", default_value = "0.0.0.0:6379")]
    pub redis_listen: SocketAddr,
    #[arg(long = "edge-mysql", env = "ROLL_EDGE_MYSQL", default_value = "0.0.0.0:3306")]
    pub mysql_listen: SocketAddr,
    #[arg(long = "edge-kafka", env = "ROLL_EDGE_KAFKA", default_value = "0.0.0.0:9092")]
    pub kafka_listen: SocketAddr,
    #[arg(long = "edge-nosql", env = "ROLL_EDGE_NOSQL", default_value = "0.0.0.0:9042")]
    pub nosql_listen: SocketAddr,
    #[arg(long = "edge-amqps", env = "ROLL_EDGE_AMQPS", default_value = "0.0.0.0:5671")]
    pub amqps_listen: SocketAddr,
    #[arg(long = "edge-mqtts", env = "ROLL_EDGE_MQTTS", default_value = "0.0.0.0:8883")]
    pub mqtts_listen: SocketAddr,
    #[arg(long = "edge-stomps", env = "ROLL_EDGE_STOMPS", default_value = "0.0.0.0:61614")]
    pub stomps_listen: SocketAddr,
    #[arg(long = "edge-mq-stream", env = "ROLL_EDGE_MQ_STREAM", default_value = "0.0.0.0:5551")]
    pub mq_stream_listen: SocketAddr,
    /// Dev mode: serve the `<name>.crt`/`<name>.key` pairs in this directory (a self-signed
    /// certificate for every edge hostname is written when it has none) instead of ACME's.
    #[arg(long = "edge-cert-dir", env = "ROLL_EDGE_CERT_DIR")]
    pub cert_dir: Option<PathBuf>,
    /// How often to look for new certificates in object storage (and renew them), in seconds.
    #[arg(long = "edge-cert-poll", env = "ROLL_EDGE_CERT_POLL_S", default_value_t = 600)]
    pub cert_poll_s: u64,
    /// The ACME directory to order certificates from (Let's Encrypt's in the cloud). Unset, this
    /// node only loads certificates others issued.
    #[arg(long = "acme-directory", env = "ROLL_ACME_DIRECTORY")]
    pub acme_directory: Option<String>,
    #[arg(long = "acme-email", env = "ROLL_ACME_EMAIL")]
    pub acme_email: Option<String>,
    /// A PEM root for the ACME server's own HTTPS (a test CA such as Pebble's).
    #[arg(long = "acme-ca-file", env = "ROLL_ACME_CA_FILE")]
    pub acme_ca_file: Option<PathBuf>,
    /// Seconds between publishing the challenge records and asking the CA to check them.
    #[arg(long = "acme-propagation", env = "ROLL_ACME_PROPAGATION_S", default_value_t = 20)]
    pub acme_propagation_s: u64,
    /// DNS edit on both zones, for DNS-01.
    #[arg(long = "cloudflare-api-token", env = "ROLL_CLOUDFLARE_API_TOKEN", hide_env_values = true)]
    pub cloudflare_api_token: Option<String>,
    #[arg(long = "cloudflare-api", env = "ROLL_CLOUDFLARE_API", default_value = roll_edge::acme::Cloudflare::API)]
    pub cloudflare_api: String,
    /// Replaces Cloudflare's published ranges (whose `CF-Connecting-IP` is believed).
    #[arg(long = "edge-cloudflare-ips", env = "ROLL_EDGE_CLOUDFLARE_IPS")]
    pub cloudflare_ips: Option<String>,
    /// Authenticated origin pulls: Cloudflare-proxied hostnames (`roll.sh`, `api.roll.sh`,
    /// `*.roll.site`) are served only to Cloudflare's origin-pull client certificate. Default:
    /// on, except in dev mode (`ROLL_EDGE_CERT_DIR`).
    #[arg(long = "edge-origin-pull", env = "ROLL_EDGE_ORIGIN_PULL", value_parser = clap::builder::BoolishValueParser::new(), num_args = 0..=1, default_missing_value = "true")]
    pub origin_pull: Option<bool>,
    /// A PEM bundle replacing the origin-pull CA built in (Cloudflare's).
    #[arg(long = "edge-origin-pull-ca", env = "ROLL_EDGE_ORIGIN_PULL_CA")]
    pub origin_pull_ca: Option<PathBuf>,
    /// Seconds a stopping node keeps its public listeners serving after `/healthz` starts failing,
    /// so the NLB takes it out first: 2 failed checks 5 s apart, then the time the NLB takes to act
    /// on them everywhere. It still sent connections 21 s in (23 December 2026), and one that comes
    /// later isn't refused under a supervisor, which holds the socket: it hangs.
    #[arg(long = "edge-drain-delay", env = "ROLL_EDGE_DRAIN_DELAY", default_value_t = 40)]
    pub drain_delay_s: u64,
    /// The dashboard (`roll.sh`), proxied with WebSockets: `http://127.0.0.1:3000` in the task.
    #[arg(long = "dashboard-upstream", env = "ROLL_DASHBOARD_UPSTREAM")]
    pub dashboard_upstream: Option<String>,
}

impl EdgeArgs {
    pub fn hostnames(&self) -> Hostnames {
        Hostnames::new(&self.domain, &self.site_domain, &self.region)
    }
}

fn env_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Point the products' own hostname settings at the edge's names, where the operator didn't set
/// them: virtual-host S3, Alternator's Host routing, previews, roll code's public URLs. Moves
/// rolld's own Kafka listener off the edge's Kafka port when they collide.
pub fn configure(args: &mut Args) {
    if !args.edge.enabled {
        return;
    }
    let hosts = args.edge.hostnames();
    args.s3_domain.get_or_insert_with(|| hosts.s3_domain());
    // The S3 endpoint storage shows (and gives Object Lambda functions).
    args.s3_public_endpoint.get_or_insert_with(|| format!("https://{}", hosts.s3_domain()));
    args.nosql.nosql_alternator_domain.get_or_insert_with(|| hosts.product_domain("nosql"));
    if !env_set("ROLL_CODE_PREVIEW_DOMAIN") {
        args.code_preview_domain = hosts.site_domain.clone();
    }
    args.code_public_url.get_or_insert_with(|| format!("https://api.{}", hosts.domain));
    args.code_gateway_url.get_or_insert_with(|| format!("https://{}", hosts.gateway_domain()));
    args.code_git_url.get_or_insert_with(|| format!("https://{}", hosts.domain));
    if !env_set("ROLL_WEB_URL") {
        args.web_url = format!("https://{}", hosts.domain);
    }
    if args.kafka.port() == args.edge.kafka_listen.port() {
        let moved = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 19092);
        info!(from = %args.kafka, to = %moved, "edge: rolld's own Kafka listener moves off the edge's port");
        args.kafka = moved;
    }
}

/// The names clients use behind the edge (docs/cloud/README.md, "Hostnames"), for the
/// connection details products hand out: `None` without the edge (they keep this node's
/// addresses). TCP products keep their port (the edge listens on the public one); HTTPS is the
/// NLB's 443.
pub struct Public {
    pub hosts: Hostnames,
    pub pg_port: u16,
    pub kafka_port: u16,
    pub nosql_port: u16,
    /// Queues: AMQPS, MQTTS, STOMP over TLS, streams over TLS.
    pub mq_ports: [u16; 4],
}

impl Public {
    pub fn of(args: &Args) -> Option<Public> {
        let e = &args.edge;
        e.enabled.then(|| Public {
            hosts: e.hostnames(),
            pg_port: e.pg_listen.port(),
            kafka_port: e.kafka_listen.port(),
            nosql_port: e.nosql_listen.port(),
            mq_ports: [e.amqps_listen.port(), e.mqtts_listen.port(), e.stomps_listen.port(), e.mq_stream_listen.port()],
        })
    }

    /// queues: every vhost at `<vhost label>.mq.<region>.<domain>` (`mq_control::host_label`),
    /// with AMQPS, MQTTS, STOMP over TLS and the stream protocol over TLS on the edge's ports and
    /// the HTTP messaging API on 443. Nothing in the clear, and no management port: those are
    /// this node's own.
    pub fn queues(&self) -> mq_control::Endpoints {
        let host = format!("{}.{}", mq_control::VHOST, self.hosts.product_domain("mq"));
        let [amqps, mqtts, stomps, stream] = self.mq_ports;
        mq_control::Endpoints {
            amqps: Some(format!("amqps://{host}:{amqps}")),
            mqtt: Some(format!("mqtts://{host}:{mqtts}")),
            stomp: Some(format!("stomp+ssl://{host}:{stomps}")),
            stream: Some(format!("rabbitmq-stream+tls://{host}:{stream}")),
            http: Some(format!("https://{host}")),
            ..Default::default()
        }
    }

    /// nosql: `<id>.nosql.<region>.<domain>:9042` over TLS (the server name picks the database),
    /// Alternator on `https://<id>.nosql.<region>.<domain>`; the shard-aware and REST ports aren't
    /// public.
    pub fn nosql(&self, cfg: &mut nosql_control::NosqlConfig) {
        let domain = self.hosts.product_domain("nosql");
        cfg.domain = Some(domain.clone());
        cfg.alternator_domain = Some(domain);
        cfg.tls = true;
        cfg.cql_port = self.nosql_port;
        cfg.cql_shard_aware_port = None;
        cfg.cql_shard_aware_port_ssl = None;
        cfg.rest_port = None;
        cfg.alternator_https_port = Some(443);
    }

    /// streams: `<stream id>.kafka.<region>.<domain>:9092` with `SASL_SSL`, HTTP on
    /// `https://<stream id>.kafka.<region>.<domain>`.
    pub fn streams(&self, cfg: &mut stream_broker::Config) {
        cfg.public_domain = Some(self.hosts.product_domain("kafka"));
        cfg.advertised_port = self.kafka_port;
        // Behind the edge every connection signs in.
        cfg.default_stream = None;
    }

    /// search: `https://<cluster>.search.<region>.<domain>` (the `Host` label names the
    /// cluster; any user's credentials work at the cluster's own host).
    pub fn search(&self, cfg: &mut search_control::SearchConfig) {
        let domain = self.hosts.product_domain("search");
        cfg.public_url = Some(format!("https://{domain}"));
        cfg.domain = Some(domain);
    }

    /// Postgres: `<endpoint>.pg.<region>.<domain>:5432`, `sslmode=require`.
    pub fn postgres(&self, cfg: &mut pg_control::Config) {
        cfg.public_domain = Some(self.hosts.product_domain("pg"));
        cfg.public_port = self.pg_port;
    }
}

/// What the edge serves, from the products this process runs (`None`: off, `ROLL_PRODUCTS`; its
/// listener isn't bound and its hostnames answer 404).
pub struct Products<'a> {
    /// The API router (every product's HTTP API, roll code, previews).
    pub api: axum::Router,
    pub pg: Option<Arc<pg_proxy::Proxy<pg_control::control::ProxyRouter>>>,
    pub redis: Option<&'a crate::redis::Redis>,
    /// roll sqlite's data API (each request runs on its database's owner).
    pub sqlite: Option<axum::Router>,
    pub mysql: Option<Arc<mysql_control::cluster::Front>>,
    pub streams: Option<Arc<stream_broker::Broker>>,
    /// Every tasks request (they run on the cell's leader).
    pub tasks: Option<axum::Router>,
    /// The S3 API (requests run on the metadata's owner).
    pub storage: Option<axum::Router>,
    pub nosql: Option<&'a crate::nosql::Nosql>,
    pub queues: Option<&'a crate::queues::Queues>,
    /// roll apps' public traffic (services' hostnames and custom domains).
    pub apps: Option<axum::Router>,
    /// roll apps' active custom domains (certificates over HTTP-01 with `ROLL_APPS_TLS=acme`).
    pub custom_domains: Option<Arc<dyn roll_edge::domains::CustomDomains>>,
    /// The Elasticsearch REST API (each request runs on its cluster's owner).
    pub search: Option<axum::Router>,
    /// The operator-token gate: the Kafka HTTP and tasks hosts carry control-plane routes too.
    pub auth: &'a crate::auth::Auth,
}

/// The edge, its listeners bound.
pub struct Edge {
    drain: Drain,
    internal: axum::Router,
    serve: futures::future::BoxFuture<'static, anyhow::Result<()>>,
}

async fn bind(addr: SocketAddr) -> anyhow::Result<TcpListener> {
    crate::listen::bind(addr).map_err(|e| anyhow::anyhow!("edge: bind {addr}: {e}"))
}

/// A listener's address as a URL this process can reach.
fn local_url(addr: SocketAddr) -> String {
    let ip = match addr.ip() {
        ip if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(ip, addr.port()))
}

type Served = futures::future::BoxFuture<'static, anyhow::Result<()>>;

fn io<F: std::future::Future<Output = std::io::Result<()>> + Send + 'static>(f: F) -> Served {
    Box::pin(async move { f.await.map_err(anyhow::Error::from) })
}


/// The fleet's one-node-at-a-time lock for the edge's jobs (certificate issuance): the cluster
/// layer's singleton, or always held on a node on its own (the memory backend owns everything).
pub struct ClusterSingleton(pub Arc<roll_cluster::Cluster>);

impl Singleton for ClusterSingleton {
    fn holds<'a>(&'a self, name: &'a str) -> futures::future::BoxFuture<'a, bool> {
        let (cluster, name) = (self.0.clone(), name.to_string());
        // `singleton` may wait on the backend: keep it off the async workers.
        Box::pin(async move { tokio::task::spawn_blocking(move || cluster.singleton(&name)).await.unwrap_or(false) })
    }
}

impl Edge {
    /// Bind every public listener and start loading certificates. `None` without `ROLL_EDGE`.
    pub async fn start(args: &Args, storage: &StorageConfig, p: Products<'_>, singleton: Arc<dyn Singleton>) -> anyhow::Result<Option<Edge>> {
        let e = &args.edge;
        if !e.enabled {
            return Ok(None);
        }
        roll_edge::install_crypto_provider();
        let hosts = match args.apps.tls {
            AppsTls::Cloudflare => e.hostnames().with_custom(),
            _ => e.hostnames(),
        };
        let drain = Drain::new();
        // The supervisor's next build: it takes connections once the node switches to it.
        drain.set_held(crate::listen::held());
        let store = CertStore::new();
        store.set_default_name(&hosts.domain);
        let apps_tls = args.apps.tls;
        // Stored certificates and the ACME account: the deployment key seals them.
        let jobs = match e.cert_dir.is_none() || apps_tls == AppsTls::Acme {
            true => Some(CertJobs::new(e, storage, args.deployment_key())?),
            false => None,
        };
        load_certificates(e, &hosts, p.sqlite.is_some() || p.mysql.is_some(), jobs.as_ref(), &store, singleton.clone(), apps_tls)?;
        // After a deployment-key rotation, the ACME account key sealed again (certificates are at
        // their renewal): only a node that seals with the new key does anything.
        if let Some(account) = jobs.as_ref().and_then(|j| j.account.clone()) {
            tokio::spawn(reseal_acme_account(account));
        }
        // Under the supervisor the sockets are shared with the process this one takes over
        // from: it takes nothing until it has a certificate to serve.
        let opts = ListenOptions { proxy_protocol: e.proxy_protocol, until_serving: crate::listen::supervised(), ..Default::default() };
        // Redis asks and waits: the edge knows best when a client can go. Kafka's and CQL's clients have several requests on a connection at
        // once: there the owner does, once it reads the end.
        let (carried, several) = (ListenOptions { ends: Ends::Quiet, ..opts }, ListenOptions { ends: Ends::Several, ..opts });
        let plain = roll_edge::tls::server_config(store.clone(), &[]);

        let mut served: Vec<Served> = vec![];
        // Custom domains' certificates (docs/apps/README.md, "Networking").
        let challenges = roll_edge::acme::Http01::new();
        match apps_tls {
            AppsTls::Acme => {
                let (Some(jobs), Some(domains)) = (&jobs, p.custom_domains.clone()) else { anyhow::bail!("ROLL_APPS_TLS=acme needs roll apps on this node") };
                let account = jobs.account.clone().ok_or_else(|| anyhow::anyhow!("ROLL_APPS_TLS=acme needs ROLL_ACME_DIRECTORY"))?;
                anyhow::ensure!(e.http_listen.is_some(), "ROLL_APPS_TLS=acme needs ROLL_EDGE_HTTP (plain HTTP, port 80 from outside) for the CA's HTTP-01 checks");
                let issuer = Arc::new(roll_edge::acme::Acme::new(account, roll_edge::acme::Solver::Http01(challenges.clone())));
                let refuse = vec![hosts.domain.clone(), hosts.site_domain.clone()];
                let certs = roll_edge::domains::DomainCerts::new(jobs.objects.clone(), jobs.sealer.clone(), store.clone(), issuer, singleton, domains, refuse, Default::default());
                tokio::spawn(Arc::new(certs).run(Duration::from_secs(30)));
            }
            // Cloudflare connects for a custom hostname with it as the server name: it gets the
            // fallback origin's certificate.
            AppsTls::Cloudflare => store.set_unknown_name(&args.apps.domain.clone().unwrap_or_else(|| format!("up.{}", hosts.site_domain))),
            AppsTls::None => {}
        }
        if let Some(addr) = e.http_listen {
            let l = bind(addr).await?;
            served.push(io(roll_edge::http::serve_plain(l, opts, challenges, drain.clone())));
        }
        // HTTPS.
        let origin_pull = match e.origin_pull.unwrap_or(e.cert_dir.is_none()) {
            true => {
                let pem = match &e.origin_pull_ca {
                    Some(f) => std::fs::read_to_string(f).map_err(|err| anyhow::anyhow!("ROLL_EDGE_ORIGIN_PULL_CA {}: {err}", f.display()))?,
                    None => roll_edge::trusted::CLOUDFLARE_ORIGIN_PULL_CA.to_string(),
                };
                let roots = roll_edge::tls::pem_certificates(&pem)?;
                Some(roll_edge::tls::server_config_verifying_clients(store.clone(), roll_edge::http::ALPN, &roots)?)
            }
            false => None,
        };
        let https = HttpsConfig {
            hosts: hosts.clone(),
            cloudflare: match &e.cloudflare_ips {
                Some(list) => roll_edge::trusted::TrustedProxies::parse(list)?,
                None => roll_edge::trusted::TrustedProxies::cloudflare(),
            },
            listen: opts,
            origin_pull,
            observe: Some(Arc::new(crate::logs::EdgeAccess)),
        };
        let routes = HttpRoutes::new(args, &p)?;
        let l = bind(e.https_listen).await?;
        let tls = roll_edge::tls::server_config(store.clone(), roll_edge::http::ALPN);
        served.push(io(roll_edge::http::serve(l, tls, Arc::new(https), Arc::new(routes), drain.clone())));
        // Postgres.
        if let Some(pg) = &p.pg {
            let l = bind(e.pg_listen).await?;
            let tls = roll_edge::tls::server_config(store.clone(), &[roll_edge::pg::ALPN]);
            let opts = ListenOptions { signs_in: Some(Duration::from_secs(20)), places: roll_sign_in::MANY, ..opts };
            served.push(io(roll_edge::pg::serve(l, tls, opts, drain.clone(), hosts.clone(), pg.clone())));
        }
        // Redis: the server name picks the database (in a cluster, spliced to its owner right
        // after the handshake).
        if let Some(r) = p.redis {
            let l = bind(e.redis_listen).await?;
            let front = r.front.clone();
            let opts = ListenOptions { signs_in: Some(redis_control::cluster::SIGNS_IN), places: roll_sign_in::MANY, ..carried };
            served.push(io(listener::serve_tls(l, plain.clone(), opts, drain.clone(), move |tls, a| {
                let place = tls.place();
                let fd = { use std::os::fd::AsRawFd; tls.get_ref().get_ref().0.as_raw_fd() as i64 };
                front.clone().serve(redis_server::conn::Fixed(tls), a.peer, a.local, a.sni, fd, place)
            })));
        }
        // roll mysql: MySQL's protocol starts in the clear and turns to TLS, whose server name
        // picks the database.
        if let Some(front) = &p.mysql {
            let l = bind(e.mysql_listen).await?;
            let (front, tls, closing) = (front.clone(), tokio_rustls::TlsAcceptor::from(plain.clone()), drain.clone());
            served.push(io(listener::serve_tcp(l, opts, drain.clone(), move |sock, peer| {
                let (front, tls, closing) = (front.clone(), tls.clone(), closing.clone());
                async move {
                    closing.until_closing(front.accept(sock, peer, Some(&tls))).await;
                }
            })));
        }
        // Kafka: one virtual broker per hostname: clients are told the name they connected with.
        if let Some(b) = &p.streams {
            let l = bind(e.kafka_listen).await?;
            let b = b.clone();
            served.push(io(listener::serve_tls(l, plain.clone(), several, drain.clone(), move |tls, a| {
                let advertised = a.sni.clone().map(|s| (s, a.local.port()));
                stream_broker::server::serve_connection(b.clone(), tls, a.peer, true, advertised)
            })));
        }
        // nosql (CQL): the server name picks the database.
        if let Some(n) = p.nosql {
            let l = bind(e.nosql_listen).await?;
            let dir: Arc<dyn nosql_server::Directory> = n.control.node.clone();
            let opts = ListenOptions { signs_in: Some(nosql_control::cluster::SIGNS_IN), ..several };
            served.push(io(listener::serve_tls(l, plain.clone(), opts, drain.clone(), move |tls, a| {
                let place = tls.place();
                let details = nosql_server::net::tls_details(tls.get_ref().get_ref().1);
                let accepted = nosql_server::conn::Accepted { peer: a.peer, sni: a.sni, shard_aware: false, tls: details, certificate: None };
                let dir = dir.clone();
                async move {
                    match place {
                        Some(place) => nosql_server::conn::serve_placed(Box::new(tls), accepted, dir, place).await,
                        None => nosql_server::conn::serve(Box::new(tls), accepted, dir).await,
                    }
                }
            })));
        }
        if let Some(q) = p.queues {
            served.extend(queue_listeners(e, q, &plain, opts, &drain).await?);
        }
        info!(https = %e.https_listen, listeners = served.len(), domain = %hosts.domain, site = %hosts.site_domain, proxy_protocol = e.proxy_protocol, "edge listening");

        // Healthy once there's a certificate to serve; draining from SIGTERM on.
        let (d, s) = (drain.clone(), store.clone());
        tokio::spawn(async move {
            while s.is_empty() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            d.set_serving(true);
        });
        let _ = STOPPING.set((drain.clone(), Duration::from_secs(e.drain_delay_s)));

        let internal = drain.router();
        let serve = Box::pin(async move { futures::future::select_all(served).await.0 });
        Ok(Some(Edge { drain, internal, serve }))
    }

    /// Shared with whatever else needs to know the node is stopping, or serving.
    pub fn drain(&self) -> Drain {
        self.drain.clone()
    }
}

/// The owner's side of the splice hop (`/internal/edge/splice`): a connection another node
/// accepted and read the tenant of, handed to the product here. On every cluster node, with the
/// edge or without (rolld's own Redis and CQL ports splice too), signed with the cluster secret;
/// `None` on a node alone.
pub fn splice_routes(cluster: &roll_cluster::Cluster, p: &Products<'_>) -> anyhow::Result<Option<axum::Router>> {
    if cluster.backend_name() == "memory" {
        return Ok(None);
    }
    let handlers = roll_edge::splice::Handlers::default();
    // A connection another node read the startup packet of: the proxy, as if it came here.
    if let Some(pg) = p.pg.clone() {
        handlers.register_saying(
            "pg",
            Arc::new(move |io, hop, asks| {
                let pg = pg.clone();
                Box::pin(async move {
                    if let Err(e) = pg.serve_spliced(io, hop.tenant, hop.client, asks).await {
                        tracing::debug!(error = %e, "edge: spliced postgres connection ended with an error");
                    }
                })
            }),
        );
    }
    // A Redis connection another node read the TLS handshake (or the first AUTH) of.
    if let Some(r) = p.redis {
        handlers.register(redis_control::cluster::PRODUCT, r.front.handler());
    }
    // A MySQL connection another node logged in, for a database this node serves.
    if let Some(front) = &p.mysql {
        handlers.register_staying(mysql_control::cluster::PRODUCT, front.handler());
    }
    // A CQL connection whose database this node serves.
    if let Some(n) = p.nosql {
        handlers.register("cql", n.splice_handler());
    }
    // A Kafka connection another node authenticated, for a stream this node owns.
    if let Some(b) = &p.streams {
        handlers.register("kafka", crate::streams::splice_handler(b.clone()));
    }
    let signer = roll_edge::splice::Signer::new(&String::from_utf8_lossy(&cluster.config().secret))?;
    Ok(Some(roll_edge::splice::router(signer, handlers)))
}

/// The edge's drain and how long it keeps serving once health checks fail.
static STOPPING: std::sync::OnceLock<(Drain, Duration)> = std::sync::OnceLock::new();

/// Run `products` (the products' drains) as the stop with the edge orders it (`roll_edge::drain`):
/// `/healthz` fails at once, the public listeners keep accepting while the NLB takes this node
/// out, then stop accepting; `products` runs (each product closing its own connections as it hands
/// its tenants off), and requests under way are answered meanwhile, until `timeout` after the signal (at a
/// handover [`crate::SWITCH_WAIT`] at most, else as long as the products always get); then the edge closes the connections left. Without the edge, `products` just
/// runs. Whether the edge was on.
///
/// `handover`: the process taking over from this one (`rolld supervise`) shares the listeners and
/// already accepts on them, and the load balancer keeps sending to the instance: stop accepting at
/// once, with no delay.
pub async fn stopping(products: impl std::future::Future<Output = ()>, handover: bool, timeout: Duration) -> bool {
    let Some((drain, delay)) = STOPPING.get() else {
        products.await;
        return false;
    };
    let delay = if handover { Duration::ZERO } else { *delay };
    let most = if handover { timeout.min(crate::SWITCH_WAIT) } else { timeout.max(delay + Duration::from_secs(30)) };
    match handover {
        true => {
            drain.set_relieved();
            info!("edge: handing over; the next process accepts on these listeners")
        }
        false => info!(delay_s = delay.as_secs(), "edge: draining; health checks fail, listeners keep accepting until the NLB lets go"),
    }
    drain
        .stop(delay, most, async {
            info!("edge: listeners stop accepting; products hand their tenants off");
            products.await
        })
        .await;
    info!("edge: closing the connections left");
    true
}

/// Returns once the clients of the protocols that the edge only carries went, or their time is over: before that, this node has to be
/// known to the nodes that it passes them on to.
pub async fn clients_went() {
    if let Some((drain, _)) = STOPPING.get() {
        drain.clients_went().await;
    }
}

/// Closes the edge's connections now (this process ends without a drain).
pub fn close() {
    if let Some((drain, _)) = STOPPING.get() {
        drain.close();
    }
}

/// The internal API's extra routes (`/healthz`) on top of `api`.
pub fn internal(api: axum::Router, edge: Option<&Edge>) -> axum::Router {
    match edge {
        Some(e) => api.merge(e.internal.clone()),
        None => api,
    }
}

/// Run the edge's listeners (forever, unless one fails); never resolves without the edge.
pub async fn serve(edge: Option<Edge>) -> anyhow::Result<()> {
    match edge {
        Some(e) => e.serve.await,
        None => std::future::pending().await,
    }
}

/// What the edge's certificate jobs share: object storage, the sealer, and the ACME account
/// (with `ROLL_ACME_DIRECTORY`), one for the edge's own names and custom domains alike.
struct CertJobs {
    objects: pg_storage::Objects,
    sealer: roll_edge::seal::Sealer,
    account: Option<Arc<roll_edge::acme::AcmeAccount>>,
}

impl CertJobs {
    fn new(e: &EdgeArgs, storage: &StorageConfig, keys: Option<&roll_keyring::DeploymentKeys>) -> anyhow::Result<Self> {
        let keys = keys.ok_or_else(|| anyhow::anyhow!("the edge needs ROLL_SECRET_KEY (stored certificates are sealed with it) or ROLL_EDGE_CERT_DIR"))?;
        let sealer = roll_edge::seal::Sealer::with_keys(keys)?;
        let objects = pg_storage::Objects::new_durable(storage)?;
        let account = e.acme_directory.as_deref().filter(|d| !d.is_empty()).map(|dir| {
            let cfg = roll_edge::acme::AcmeConfig {
                email: e.acme_email.clone().filter(|m| !m.is_empty()),
                ca_file: e.acme_ca_file.clone(),
                propagation: Duration::from_secs(e.acme_propagation_s),
                ..roll_edge::acme::AcmeConfig::new(dir)
            };
            roll_edge::acme::AcmeAccount::new(cfg, objects.clone(), sealer.clone())
        });
        Ok(Self { objects, sealer, account })
    }
}

/// The ACME account key sealed again under a rotated deployment key (docs/secrets.md, "Key
/// rotation"), said in the node's log, where the edge's certificates are: `edge: reseal` with
/// `key`, `resealed` and `unopened`, a warning (`deploy.sh diagnose` shows those) when no key here
/// opens it. Tried again every 5 minutes while object storage fails.
async fn reseal_acme_account(account: Arc<roll_edge::acme::AcmeAccount>) {
    loop {
        match account.reseal().await {
            Ok(None) => return,
            Ok(Some(r)) if r.unopened > 0 => {
                return tracing::warn!(key = %r.key, resealed = r.resealed, unopened = r.unopened, "edge: reseal: no deployment key here opens the ACME account key");
            }
            Ok(Some(r)) => return tracing::info!(key = %r.key, resealed = r.resealed, unopened = r.unopened, "edge: reseal"),
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "edge: reseal of the ACME account key failed; trying again in 5 minutes"),
        }
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

fn load_certificates(e: &EdgeArgs, hosts: &Hostnames, databases: bool, jobs: Option<&CertJobs>, store: &Arc<CertStore>, singleton: Arc<dyn Singleton>, apps_tls: AppsTls) -> anyhow::Result<()> {
    if let Some(dir) = &e.cert_dir {
        let mut d = roll_edge::tls::CertDir::new(dir);
        d.ensure_self_signed(&hosts.all_cert_names(databases))?;
        d.reload(store)?;
        tokio::spawn(d.watch(store.clone(), Duration::from_secs(5)));
        return Ok(());
    }
    let jobs = jobs.ok_or_else(|| anyhow::anyhow!("the edge needs ROLL_SECRET_KEY or ROLL_EDGE_CERT_DIR"))?;
    let issuer: Option<Arc<dyn roll_edge::acme::Issuer>> = match (&jobs.account, e.cloudflare_api_token.as_deref()) {
        (Some(account), Some(token)) => {
            let dns = Arc::new(roll_edge::acme::Cloudflare::new(token, &e.cloudflare_api)?);
            Some(Arc::new(roll_edge::acme::Acme::new(account.clone(), roll_edge::acme::Solver::Dns01(dns))))
        }
        // HTTP-01 for custom domains needs no DNS API; the edge's own wildcards do.
        (Some(_), None) if apps_tls == AppsTls::Acme => {
            warn!("edge: no ROLL_CLOUDFLARE_API_TOKEN; the edge's own names aren't issued (DNS-01), only custom domains (HTTP-01)");
            None
        }
        (Some(_), None) => anyhow::bail!("ROLL_ACME_DIRECTORY needs ROLL_CLOUDFLARE_API_TOKEN (DNS-01)"),
        (None, _) => {
            warn!("edge: no ROLL_ACME_DIRECTORY; serving only certificates other nodes issued");
            None
        }
    };
    let manager = Arc::new(CertManager::new(jobs.objects.clone(), jobs.sealer.clone(), store.clone(), hosts.cert_sets(databases), issuer, singleton));
    tokio::spawn(manager.run(Duration::from_secs(e.cert_poll_s.max(1))));
    Ok(())
}

async fn queue_listeners(e: &EdgeArgs, q: &crate::queues::Queues, plain: &Arc<tokio_rustls::rustls::ServerConfig>, opts: ListenOptions, drain: &Drain) -> anyhow::Result<Vec<Served>> {
    let mut out: Vec<Served> = vec![];
    let opts = ListenOptions { signs_in: Some(Duration::from_secs(30)), ..opts };
    let l = bind(e.amqps_listen).await?;
    let b = q.broker.clone();
    let amqp10 = mq_amqp10::handoff(mq_amqp10::Config { listen: e.amqps_listen, ..Default::default() });
    out.push(io(listener::serve_tls(l, plain.clone(), opts, drain.clone(), move |tls, a| {
        let (b, amqp10, signed_in) = (b.clone(), amqp10.clone(), signs_in(tls.place()));
        async move {
            if let Err(err) = mq_amqp::serve_client(b, tls, a.peer, a.local, true, Some(amqp10), Box::new(signed_in)).await {
                tracing::debug!(peer = %a.peer, error = %err, "edge: amqps connection ended");
            }
        }
    })));
    let l = bind(e.mqtts_listen).await?;
    let (b, cfg) = (q.broker.clone(), Arc::new(mq_mqtt::Config { listen: e.mqtts_listen, ..Default::default() }));
    out.push(io(listener::serve_tls(l, plain.clone(), opts, drain.clone(), move |tls, a| {
        let (b, cfg, signed_in) = (b.clone(), cfg.clone(), signs_in(tls.place()));
        async move {
            if let Err(err) = mq_mqtt::serve_client(b, tls, a.peer, a.local, true, cfg, signed_in).await {
                tracing::debug!(peer = %a.peer, error = %err, "edge: mqtts connection ended");
            }
        }
    })));
    let l = bind(e.stomps_listen).await?;
    let (b, cfg) = (q.broker.clone(), Arc::new(mq_stomp::Config { listen: e.stomps_listen, ..Default::default() }));
    out.push(io(listener::serve_tls(l, plain.clone(), opts, drain.clone(), move |tls, a| {
        let (b, cfg, signed_in) = (b.clone(), cfg.clone(), signs_in(tls.place()));
        async move {
            if let Err(err) = mq_stomp::serve_client(b, tls, a.peer, a.local, true, cfg, signed_in).await {
                tracing::debug!(peer = %a.peer, error = %err, "edge: stomp TLS connection ended");
            }
        }
    })));
    // Streams: one virtual node at the name and port the client used (a client without a server
    // name is told the default vhost's), so `Metadata` never hands out a node's own address; the
    // stream's router reaches it wherever it runs.
    let l = bind(e.mq_stream_listen).await?;
    let stream = q.stream.clone();
    let unnamed = format!("{}.{}", mq_control::host_label("/"), e.hostnames().product_domain("mq"));
    out.push(io(listener::serve_tls(l, plain.clone(), opts, drain.clone(), move |tls, a| {
        let (stream, signed_in) = (stream.clone(), signs_in(tls.place()));
        let advertised = (a.sni.clone().unwrap_or_else(|| unnamed.clone()), a.local.port());
        async move {
            if let Err(err) = stream.serve_client(tls, a.peer, a.local, true, Some(advertised), signed_in).await {
                tracing::debug!(peer = %a.peer, error = %err, "edge: stream TLS connection ended");
            }
        }
    })));
    Ok(out)
}

/// What a protocol calls once it knows its client's user: the `place` is given back.
fn signs_in(place: Option<roll_sign_in::Place>) -> impl FnOnce() + Send + 'static {
    move || {
        if let Some(p) = place {
            p.signed_in();
        }
    }
}

/// The HTTPS listener's table: hostname → router or upstream.
struct HttpRoutes {
    api: axum::Router,
    dashboard: Option<Upstream>,
    redis: Option<axum::Router>,
    sqlite: Option<axum::Router>,
    kafka: Option<axum::Router>,
    tasks: Option<axum::Router>,
    s3: Option<axum::Router>,
    alternator: Option<axum::Router>,
    search: Option<axum::Router>,
    /// Queues: web-STOMP, web-MQTT and the HTTP messaging API, on their own listeners.
    mq: Option<(Upstream, Upstream, Upstream)>,
    apps: Option<axum::Router>,
}

impl HttpRoutes {
    fn new(args: &Args, p: &Products<'_>) -> anyhow::Result<Self> {
        let e = &args.edge;
        let mq = match p.queues {
            Some(_) => {
                let a = &args.queues;
                Some((Upstream::new(&local_url(a.web_stomp))?, Upstream::new(&local_url(a.web_mqtt))?, Upstream::new(&local_url(a.http))?))
            }
            None => None,
        };
        // Their access lines report the matched route (crate::logs).
        let logged = |r: axum::Router| r.layer(axum::middleware::from_fn(crate::logs::access));
        Ok(Self {
            api: p.api.clone(),
            dashboard: e.dashboard_upstream.as_deref().filter(|u| !u.is_empty()).map(Upstream::new).transpose()?,
            redis: p.redis.map(|r| logged(r.rest_router())),
            sqlite: p.sqlite.clone().map(logged),
            kafka: p.streams.clone().map(|b| logged(p.auth.gate("kafka", stream_broker::http::router(b)))),
            tasks: p.tasks.clone().map(|t| logged(p.auth.gate("tasks", t))),
            s3: p.storage.clone().map(logged),
            alternator: p.nosql.map(|n| logged(n.alternator_router())),
            search: p.search.clone().map(logged),
            mq,
            apps: p.apps.clone().map(logged),
        })
    }
}

/// Which WebSocket protocol an upgrade asks for (`mqtt`, `v12.stomp`, …).
fn websocket_protocol(headers: &HeaderMap) -> Option<String> {
    headers.get(header::SEC_WEBSOCKET_PROTOCOL).and_then(|v| v.to_str().ok()).map(str::to_ascii_lowercase)
}

impl Routes for HttpRoutes {
    fn target(&self, host: &Host, uri: &Uri, headers: &HeaderMap) -> Target {
        let router = |r: &Option<axum::Router>| r.clone().map_or(Target::NotFound, Target::Router);
        match host {
            // Model gateways' addresses: the API router's layer in front of the gate decides by Host
            // (code_control::agents::public).
            Host::Api | Host::Preview(_) | Host::Gateway(_) => Target::Router(self.api.clone()),
            Host::Git => Target::Prefixed("/git", self.api.clone()),
            Host::Dashboard if roll_edge::hosts::is_git_path(uri.path()) => Target::Prefixed("/git", self.api.clone()),
            // roll packages' registry (docs/packages/README.md, "Hosts"): `roll.sh/<owner>/<name>`
            // images, served by rolld's router unprefixed.
            Host::Dashboard if roll_edge::hosts::is_registry_path(uri.path()) => Target::Router(self.api.clone()),
            // The data host serves the registry only.
            Host::Oci if roll_edge::hosts::is_registry_path(uri.path()) => Target::Router(self.api.clone()),
            Host::Oci => Target::NotFound,
            Host::Dashboard => self.dashboard.clone().map_or(Target::NotFound, Target::Proxy),
            Host::Redis(_) => router(&self.redis),
            Host::Sqlite(_) => router(&self.sqlite),
            Host::Kafka(_) => router(&self.kafka),
            Host::Tasks => router(&self.tasks),
            Host::S3 { .. } => router(&self.s3),
            Host::Nosql(_) => router(&self.alternator),
            Host::Search(_) => router(&self.search),
            Host::Mq(_) => match &self.mq {
                Some((stomp, mqtt, http)) => match websocket_protocol(headers) {
                    Some(p) if p.contains("mqtt") => Target::Proxy(mqtt.clone()),
                    Some(p) if p.contains("stomp") => Target::Proxy(stomp.clone()),
                    _ => Target::Proxy(http.clone()),
                },
                None => Target::NotFound,
            },
            // roll apps: services' hostnames, and any other name (a custom domain, which the apps
            // router knows or answers 404 for).
            Host::App(_) | Host::Custom | Host::Unknown => router(&self.apps),
            // Public buckets and sites come through the CDN Worker, not straight here.
            Host::Pg(_) | Host::Mysql(_) | Host::Site(_) | Host::Origin => Target::NotFound,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use tower::ServiceExt;

    /// A cluster node takes spliced connections whether or not it runs the edge (rolld's own Redis
    /// and CQL ports splice to owners too); a node alone has nothing to take them for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_cluster_node_takes_spliced_connections() {
        let args = crate::Args::parse_from(["rolld"]);
        let auth = crate::auth::Auth::new(&args).unwrap();
        let products = Products { api: axum::Router::new(), pg: None, redis: None, sqlite: None, mysql: None, streams: None, tasks: None, storage: None, nosql: None, queues: None, apps: None, custom_domains: None, search: None, auth: &auth };
        let cfg = |id: &str| roll_cluster::ClusterConfig::for_tests(id, "http://127.0.0.1:9", b"splice test cluster secret".to_vec());
        let alone = roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::solo()), cfg("alone")).unwrap();
        assert!(splice_routes(&alone, &products).unwrap().is_none());

        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("cluster.db")), "splice").unwrap();
        let member = steps::aside(|| roll_cluster::Cluster::join(Box::new(roll_cluster::Postgres::new(db)), cfg("member"))).unwrap();
        let routes = splice_routes(&member, &products).unwrap().expect("mounted on a cluster node");
        // Mounted (a plain GET isn't an upgrade); the hop's signature and handlers are roll-edge's.
        let resp = routes.oneshot(axum::http::Request::get(roll_edge::splice::PATH).body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
    }
}
