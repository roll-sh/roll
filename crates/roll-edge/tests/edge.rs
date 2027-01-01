//! The edge's listeners with real TLS clients: Host routing and client addresses on the HTTPS
//! listener, certificates renewed in object storage and served without a restart, the health
//! check through a drain, and a TCP splice to another node.

use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Uri};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use pg_storage::{Objects, StorageConfig};
use roll_edge::acme::Issuer;
use roll_edge::certs::{CertManager, LocalSingleton, Singleton};
use roll_edge::http::{HttpsConfig, Target, Upstream};
use roll_edge::leaving::Ends;
use roll_edge::listener::ListenOptions;
use roll_edge::seal::Sealer;
use roll_edge::tls::{CertPem, CertStore};
use roll_edge::trusted::TrustedProxies;
use roll_edge::{Drain, Host, Hostnames, proxy_protocol};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};

fn hosts() -> Hostnames {
    Hostnames::new("roll.test", "rollsite.test", "r1")
}

/// A client that trusts exactly `roots`, with a client certificate to show when asked.
fn connector(roots: &[CertificateDer<'static>], client: Option<&CertPem>) -> TlsConnector {
    use rustls::pki_types::PrivateKeyDer;
    use rustls::pki_types::pem::PemObject;
    let mut store = RootCertStore::empty();
    for r in roots {
        store.add(r.clone()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(store);
    let cfg = match client {
        Some(c) => builder.with_client_auth_cert(vec![leaf(c)], PrivateKeyDer::from_pem_slice(c.key.as_bytes()).unwrap()).unwrap(),
        None => builder.with_no_client_auth(),
    };
    TlsConnector::from(Arc::new(cfg))
}

/// A CA standing in for Cloudflare's origin-pull CA, and a client certificate it issued.
fn origin_pull_ca() -> (CertificateDer<'static>, CertPem) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca.distinguished_name.push(rcgen::DnType::CommonName, "origin-pull.test");
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca, ca_key);
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
    let cert = params.signed_by(&key, &issuer).unwrap();
    (ca_cert.der().clone(), CertPem { chain: cert.pem(), key: key.serialize_pem() })
}

fn leaf(pem: &CertPem) -> CertificateDer<'static> {
    use rustls::pki_types::pem::PemObject;
    CertificateDer::pem_slice_iter(pem.chain.as_bytes()).next().unwrap().unwrap()
}

/// Connect to `addr` as `from` (a PROXY v2 header first) and finish a TLS handshake for `name`.
async fn tls_connect(addr: SocketAddr, from: SocketAddr, name: &str, c: &TlsConnector) -> tokio_rustls::client::TlsStream<TcpStream> {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(&proxy_protocol::encode_v2(from, addr)).await.unwrap();
    c.connect(ServerName::try_from(name.to_string()).unwrap(), tcp).await.unwrap()
}

/// One HTTP/1.1 request: (status, body).
async fn request(addr: SocketAddr, from: &str, host: &str, path: &str, headers: &[(&str, &str)], c: &TlsConnector) -> (u16, String) {
    let mut tls = tls_connect(addr, from.parse().unwrap(), host, c).await;
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    tls.write_all(req.as_bytes()).await.unwrap();
    tls.flush().await.unwrap();
    let mut out = Vec::new();
    let _ = tls.read_to_end(&mut out).await;
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (status, body)
}

async fn spawn_router(router: axum::Router) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    addr
}

fn xff(h: &HeaderMap) -> String {
    h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("-").to_string()
}

#[tokio::test]
async fn https_routes_by_host_and_tells_handlers_the_client() {
    let hosts = hosts().with_custom();
    let cert = roll_edge::tls::self_signed(&hosts.all_cert_names(true)).unwrap();
    let store = CertStore::new();
    store.install(&cert.parse().unwrap());

    // Two routers on the API side, and a dashboard upstream with a WebSocket.
    let api = axum::Router::new()
        .route("/whoami", get(|ConnectInfo(c): ConnectInfo<SocketAddr>, h: HeaderMap| async move { format!("api {c} {}", xff(&h)) }))
        .route("/git/{*rest}", get(|uri: Uri, h: HeaderMap| async move { format!("git {} {}", uri.path(), xff(&h)) }));
    let tasks = axum::Router::new().route("/", get(|| async { "tasks" }));
    let dashboard = axum::Router::new()
        .route("/ws", get(|ws: axum::extract::ws::WebSocketUpgrade| async move {
            ws.on_upgrade(|mut s| async move {
                while let Some(Ok(m)) = s.recv().await {
                    if s.send(m).await.is_err() {
                        break;
                    }
                }
            })
        }))
        .fallback(|uri: Uri, h: HeaderMap| async move { format!("dashboard {} {}", uri.path(), xff(&h)) });
    let upstream = Upstream::new(&format!("http://{}", spawn_router(dashboard).await)).unwrap();

    let routes = move |host: &Host, uri: &Uri, _: &HeaderMap| match host {
        Host::Api => Target::Router(api.clone()),
        Host::Git => Target::Prefixed("/git", api.clone()),
        Host::Dashboard if roll_edge::hosts::is_git_path(uri.path()) => Target::Prefixed("/git", api.clone()),
        Host::Dashboard => Target::Proxy(upstream.clone()),
        Host::Tasks => Target::Router(tasks.clone()),
        Host::Custom => Target::Router(api.clone()),
        _ => Target::NotFound,
    };
    let (pull_ca, pull_client) = origin_pull_ca();
    let origin_pull = Some(roll_edge::tls::server_config_verifying_clients(store.clone(), roll_edge::http::ALPN, &[pull_ca]).unwrap());
    let cfg = HttpsConfig { hosts, cloudflare: TrustedProxies::parse("198.51.100.0/24").unwrap(), listen: ListenOptions { proxy_protocol: true, ..Default::default() }, origin_pull, observe: None };
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let tls = roll_edge::tls::server_config(store, roll_edge::http::ALPN);
    tokio::spawn(roll_edge::http::serve(l, tls, Arc::new(cfg), Arc::new(routes), Drain::new()));
    // Cloudflare shows its origin-pull certificate; anyone else has none to show.
    let c = connector(&[leaf(&cert)], Some(&pull_client));
    let direct = connector(&[leaf(&cert)], None);

    // The PROXY header's source is the client; what the client says about itself isn't.
    let (s, body) = request(addr, "203.0.113.7:4242", "api.roll.test", "/whoami", &[("X-Forwarded-For", "10.9.9.9")], &c).await;
    assert_eq!((s, body.as_str()), (200, "api 203.0.113.7:4242 203.0.113.7"));
    let (s, body) = request(addr, "203.0.113.7:4242", "tasks.r1.roll.test", "/", &[], &direct).await;
    assert_eq!((s, body.as_str()), (200, "tasks"), "DNS-only hostnames need no client certificate");
    // Proxied hostnames only through Cloudflare: no handshake without its certificate, and no
    // proxied Host on a connection that came in under a DNS-only name.
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(&proxy_protocol::encode_v2("203.0.113.7:1".parse().unwrap(), addr)).await.unwrap();
    let refused = async {
        let mut tls = direct.connect(ServerName::try_from("api.roll.test").unwrap(), tcp).await?;
        tls.write_all(b"GET /whoami HTTP/1.1\r\nHost: api.roll.test\r\nConnection: close\r\n\r\n").await?;
        tls.flush().await?;
        let mut out = Vec::new();
        tls.read_to_end(&mut out).await?;
        Ok::<_, std::io::Error>(out)
    };
    assert!(refused.await.is_err_or_empty(), "no handshake without the origin-pull certificate");
    let mut tls = tls_connect(addr, "203.0.113.7:1".parse().unwrap(), "git.roll.test", &direct).await;
    tls.write_all(b"GET /whoami HTTP/1.1\r\nHost: api.roll.test\r\nConnection: close\r\n\r\n").await.unwrap();
    tls.flush().await.unwrap();
    let mut out = String::new();
    let _ = tls.read_to_string(&mut out).await;
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    // `.git` paths on the dashboard's host go to code, the rest to the dashboard.
    let (_, body) = request(addr, "203.0.113.7:1", "roll.test", "/o/r.git/info/refs", &[], &c).await;
    assert_eq!(body, "git /git/o/r.git/info/refs 203.0.113.7");
    // Cloudflare's CF-Connecting-IP counts on a proxied hostname from a Cloudflare address…
    let (_, body) = request(addr, "198.51.100.7:1", "roll.test", "/dashboard", &[("CF-Connecting-IP", "192.0.2.44")], &c).await;
    assert_eq!(body, "dashboard /dashboard 192.0.2.44");
    let (_, body) = request(addr, "203.0.113.7:1", "roll.test", "/dashboard", &[("CF-Connecting-IP", "192.0.2.44")], &c).await;
    assert_eq!(body, "dashboard /dashboard 203.0.113.7", "not from anyone else");
    let (_, body) = request(addr, "198.51.100.7:1", "git.roll.test", "/o/r.git/info/refs", &[("CF-Connecting-IP", "192.0.2.44")], &direct).await;
    assert_eq!(body, "git /git/o/r.git/info/refs 198.51.100.7", "nor on a DNS-only hostname");
    let (s, _) = request(addr, "203.0.113.7:1", "ep1.pg.r1.roll.test", "/", &[], &c).await;
    assert_eq!(s, 404);
    // A customer's own domain comes through Cloudflare too: its visitor is who Cloudflare names,
    // and nobody reaches it around Cloudflare.
    let asks = |from: &'static str, c: TlsConnector| async move {
        let mut tls = tls_connect(addr, from.parse().unwrap(), "api.roll.test", &c).await;
        tls.write_all(b"GET /whoami HTTP/1.1\r\nHost: shop.example.com\r\nCF-Connecting-IP: 192.0.2.44\r\nConnection: close\r\n\r\n").await.unwrap();
        tls.flush().await.unwrap();
        let mut out = String::new();
        let _ = tls.read_to_string(&mut out).await;
        out
    };
    assert!(asks("198.51.100.7:1", c.clone()).await.ends_with("api 192.0.2.44:0 192.0.2.44"));
    let mut tls = tls_connect(addr, "198.51.100.7:1".parse().unwrap(), "git.roll.test", &direct).await;
    tls.write_all(b"GET /whoami HTTP/1.1\r\nHost: shop.example.com\r\nConnection: close\r\n\r\n").await.unwrap();
    tls.flush().await.unwrap();
    let mut out = String::new();
    let _ = tls.read_to_string(&mut out).await;
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");

    // WebSockets pass through the dashboard's proxy.
    let tls = tls_connect(addr, "203.0.113.7:1".parse().unwrap(), "roll.test", &c).await;
    let (mut ws, _) = tokio_tungstenite::client_async("wss://roll.test/ws", tls).await.unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::text("ping")).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(got.into_text().unwrap().as_str(), "ping");
}

/// Issues self-signed certificates that expire in 10 days, so every sync renews them.
#[derive(Default)]
struct ShortLived {
    issued: AtomicUsize,
}

impl Issuer for ShortLived {
    fn issue<'a>(&'a self, names: &'a [String]) -> futures::future::BoxFuture<'a, anyhow::Result<CertPem>> {
        Box::pin(async move {
            self.issued.fetch_add(1, Ordering::SeqCst);
            let mut params = rcgen::CertificateParams::new(names.to_vec())?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
            params.not_after = rcgen::date_time_ymd(1970, 1, 1) + (now + Duration::from_secs(10 * 86_400));
            let key = rcgen::KeyPair::generate()?;
            let cert = params.self_signed(&key)?;
            Ok(CertPem { chain: cert.pem(), key: key.serialize_pem() })
        })
    }
}

/// A failed handshake reads as an error, or as the connection closing with nothing said.
trait ErrOrEmpty {
    fn is_err_or_empty(&self) -> bool;
}

impl ErrOrEmpty for std::io::Result<Vec<u8>> {
    fn is_err_or_empty(&self) -> bool {
        self.as_ref().map_or(true, |v| v.is_empty())
    }
}

struct NotHolding;

impl Singleton for NotHolding {
    fn holds<'a>(&'a self, _: &'a str) -> futures::future::BoxFuture<'a, bool> {
        Box::pin(std::future::ready(false))
    }
}

/// The certificate a TLS client gets for `name`.
async fn served_cert(addr: SocketAddr, name: &str) -> CertificateDer<'static> {
    // Trust anything: the test compares the certificate itself.
    #[derive(Debug)]
    struct Any;
    impl rustls::client::danger::ServerCertVerifier for Any {
        fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: rustls::pki_types::UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().dangerous().with_custom_certificate_verifier(Arc::new(Any)).with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let tls = TlsConnector::from(Arc::new(cfg)).connect(ServerName::try_from(name.to_string()).unwrap(), tcp).await.unwrap();
    tls.get_ref().1.peer_certificates().unwrap()[0].clone().into_owned()
}

#[tokio::test]
async fn a_renewed_certificate_is_served_without_a_restart() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("edge-certs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let objects = Objects::new(&StorageConfig::Local(dir.clone())).unwrap();
    let sealer = Sealer::new("0123456789abcdef0123456789abcdef").unwrap();
    let sets = hosts().cert_sets(true);
    let issuer = Arc::new(ShortLived::default());
    let manager = |store: &Arc<CertStore>, issuer: Option<Arc<dyn Issuer>>, singleton: Arc<dyn Singleton>| CertManager::new(objects.clone(), sealer.clone(), store.clone(), sets.clone(), issuer, singleton);

    // A node that doesn't hold the `acme` singleton never orders.
    let idle = manager(&CertStore::new(), Some(issuer.clone()), Arc::new(NotHolding));
    idle.sync_once().await.unwrap();
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 0);

    // The issuing node orders every set; another node, serving, loads what it stored.
    let issuing = manager(&CertStore::new(), Some(issuer.clone()), Arc::new(LocalSingleton));
    issuing.sync_once().await.unwrap();
    let sets_n = sets.len();
    assert_eq!(issuer.issued.load(Ordering::SeqCst), sets_n);
    let stored = objects.get(&roll_edge::certs::object_key("product")).await.unwrap().unwrap();
    assert!(!stored.windows(11).any(|w| w == b"PRIVATE KEY"), "keys are stored sealed");
    let store = CertStore::new();
    let serving = manager(&store, None, Arc::new(LocalSingleton));
    serving.sync_once().await.unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let tls = roll_edge::tls::server_config(store.clone(), &[]);
    tokio::spawn(roll_edge::listener::serve_tls(l, tls, ListenOptions::default(), Drain::new(), |mut s, _| async move {
        let _ = s.write_all(b"hi").await;
    }));
    let first = served_cert(addr, "api.roll.test").await;

    // Within 30 days of expiry: the issuing node renews; the serving node picks it up on its next
    // poll, with the listener still up.
    issuing.sync_once().await.unwrap();
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 2 * sets_n);
    assert_eq!(served_cert(addr, "api.roll.test").await, first, "not before it polls");
    serving.sync_once().await.unwrap();
    let renewed = served_cert(addr, "api.roll.test").await;
    assert_ne!(renewed, first);
    assert_ne!(served_cert(addr, "x.s3.r1.rollsite.test").await, renewed, "user content has its own certificate");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn healthz_follows_serving_and_draining() {
    use tower::ServiceExt;
    let drain = Drain::new();
    let status = |d: &Drain| {
        let r = d.router();
        async move {
            let resp = r.oneshot(axum::http::Request::get("/healthz").body(axum::body::Body::empty()).unwrap()).await.unwrap();
            (resp.status().as_u16(), resp.headers().get("retry-after").is_some())
        }
    };
    assert_eq!(status(&drain).await, (503, true), "starting");
    drain.set_serving(true);
    drain.set_waiting(Some("reading roll's policy"));
    assert_eq!(status(&drain).await, (503, true), "serving, without what it needs");
    drain.set_waiting(None);
    assert_eq!(status(&drain).await, (200, false));
    let waiting = tokio::spawn({
        let d = drain.clone();
        async move { d.draining().await }
    });
    drain.start();
    assert_eq!(status(&drain).await, (503, true), "draining");
    tokio::time::timeout(Duration::from_secs(1), waiting).await.unwrap().unwrap();
}

/// A stopping node answers on the connections a proxy keeps open, and has each one closed by the
/// answer, not under a request: the load balancer only moves new connections.
#[tokio::test]
async fn a_draining_node_closes_a_kept_connection_with_its_answer() {
    let (addr, c, drain) = serving(axum::Router::new().route("/", get(|| async { "answer" }))).await;
    let mut kept = kept_open(addr, &c).await;
    drain.start();
    kept.write_all(ASK).await.unwrap();
    let got = rest(&mut kept).await;
    assert!(got.starts_with("HTTP/1.1 200") && got.to_lowercase().contains("connection: close") && got.ends_with("answer"), "{got}");
}

const ASK: &[u8] = b"GET / HTTP/1.1\r\nHost: api.roll.test\r\n\r\n";

/// The HTTPS listener in front of `api`: its address, a client for it, and its drain.
async fn serving(api: axum::Router) -> (SocketAddr, TlsConnector, Drain) {
    serving_seen(api, None).await
}

async fn serving_seen(api: axum::Router, observe: Option<Arc<dyn roll_edge::http::Observe>>) -> (SocketAddr, TlsConnector, Drain) {
    let hosts = hosts();
    let cert = roll_edge::tls::self_signed(&hosts.all_cert_names(true)).unwrap();
    let store = CertStore::new();
    store.install(&cert.parse().unwrap());
    let routes = move |_: &Host, _: &Uri, _: &HeaderMap| Target::Router(api.clone());
    let cfg = HttpsConfig { hosts, cloudflare: TrustedProxies::parse("").unwrap(), listen: ListenOptions { proxy_protocol: true, ..Default::default() }, origin_pull: None, observe };
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let drain = Drain::new();
    drain.set_serving(true);
    tokio::spawn(roll_edge::http::serve(l, roll_edge::tls::server_config(store, roll_edge::http::ALPN), Arc::new(cfg), Arc::new(routes), drain.clone()));
    (addr, connector(&[leaf(&cert)], None), drain)
}

/// A client that leaves before its answer begins is told of, with the route it waited at and whether the node was stopping; one that
/// got its answer isn't, nor one whose handler panicked.
#[tokio::test]
async fn a_client_that_leaves_before_its_answer_is_told_of() {
    /// The method, the route, how long it waited, and whether the node was stopping.
    type Seen = (String, Option<String>, Duration, bool);
    #[derive(Default)]
    struct Left(std::sync::Mutex<Vec<Seen>>);
    impl roll_edge::http::Observe for Left {
        fn name(&self, _: &Host) -> &'static str {
            "api"
        }
        fn observe(&self, _: &Host, _: &axum::http::Method, _: std::time::Instant, resp: axum::response::Response) -> axum::response::Response {
            resp
        }
        fn left(&self, _: &Host, method: &axum::http::Method, started: std::time::Instant, route: Option<&str>, stopping: bool) {
            self.0.lock().unwrap().push((method.to_string(), route.map(str::to_string), started.elapsed(), stopping));
        }
    }
    // (As rolld's access layer does.)
    let says = axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| async move {
        if let (Some(r), Some(m)) = (req.extensions().get::<roll_edge::drain::Route>(), req.extensions().get::<axum::extract::MatchedPath>()) {
            r.is(m.as_str());
        }
        next.run(req).await
    });
    let api = axum::Router::new().route("/", get(|| async { "answer" })).route("/slow/{id}", get(|| async { std::future::pending::<&str>().await }));
    let api = api.route("/broken", get(|| async { if true { panic!("a handler's") } })).layer(says);
    let left = Arc::new(Left::default());
    let (addr, c, drain) = serving_seen(api, Some(left.clone())).await;
    let mut io = kept_open(addr, &c).await;
    io.write_all(b"GET /broken HTTP/1.1\r\nHost: api.roll.test\r\n\r\n").await.unwrap();
    let _ = io.read_to_end(&mut Vec::new()).await;
    let mut io = kept_open(addr, &c).await;
    io.write_all(b"GET /slow/hidden?also=hidden HTTP/1.1\r\nHost: api.roll.test\r\n\r\n").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(left.0.lock().unwrap().is_empty(), "it still waits");
    drain.start();
    drop(io);
    for _ in 0..200 {
        if !left.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let left = left.0.lock().unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!((left[0].0.as_str(), left[0].1.as_deref()), ("GET", Some("/slow/{id}")));
    assert!(left[0].2 >= Duration::from_millis(100) && left[0].3, "{left:?}");
}

/// A connection that had an answer (to [`ASK`]) and stays open.
async fn kept_open(addr: SocketAddr, c: &TlsConnector) -> tokio_rustls::client::TlsStream<TcpStream> {
    let mut kept = tls_connect(addr, "203.0.113.7:1".parse().unwrap(), "api.roll.test", c).await;
    kept.write_all(ASK).await.unwrap();
    let mut buf = vec![0; 4096];
    let mut first = String::new();
    while !first.ends_with("answer") {
        let n = kept.read(&mut buf).await.unwrap();
        assert!(n > 0, "kept open: {first}");
        first.push_str(std::str::from_utf8(&buf[..n]).unwrap());
    }
    assert!(!first.to_lowercase().contains("connection: close"), "{first}");
    kept
}

trait Both: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Both for T {}

/// What the server still says on `io` until it closes it; then the client closes it too.
async fn rest(io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> String {
    let mut got = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), io.read_to_string(&mut got)).await.expect("closed after its answer");
    let _ = io.shutdown().await;
    got
}

/// A stop answers on every connection the listener took, though nothing was asked on it when the
/// stop began: the request may be on its way. One nobody ever asks on holds it up for a few
/// seconds only.
#[tokio::test]
async fn a_stop_answers_on_every_connection_it_took() {
    let (addr, c, drain) = serving(axum::Router::new().route("/", get(|| async { "answer" }))).await;
    let from: SocketAddr = "203.0.113.7:1".parse().unwrap();
    let name = ServerName::try_from("api.roll.test").unwrap();
    // As the stop begins: one connected, no more.
    let new = TcpStream::connect(addr).await.unwrap();
    // One in the middle of its TLS handshake: half its first message is sent.
    let mut half = TcpStream::connect(addr).await.unwrap();
    half.write_all(&proxy_protocol::encode_v2(from, addr)).await.unwrap();
    let (near, mut far) = tokio::io::duplex(1 << 16);
    let handshake = tokio::spawn(c.connect(name.clone(), near));
    let mut hello = [0; 100];
    far.read_exact(&mut hello).await.unwrap();
    half.write_all(&hello).await.unwrap();
    // One past it, one that never says a word, and one a proxy keeps after an answer. The listener
    // takes them in order: with this last one's answer it has them all.
    let greeted = tls_connect(addr, from, "api.roll.test", &c).await;
    let _silent = TcpStream::connect(addr).await.unwrap();
    let kept = kept_open(addr, &c).await;

    let stop = tokio::spawn({
        let drain = drain.clone();
        async move { drain.stop(Duration::ZERO, Duration::ZERO, async {}).await }
    });
    drain.refusing().await;
    let moment = || tokio::time::sleep(Duration::from_millis(200));
    moment().await;
    let new = {
        let mut tcp = new;
        tcp.write_all(&proxy_protocol::encode_v2(from, addr)).await.unwrap();
        c.connect(name, tcp).await.unwrap()
    };
    tokio::spawn(async move { tokio::io::copy_bidirectional(&mut far, &mut half).await });
    let handshake = handshake.await.unwrap().unwrap();
    moment().await;
    let mut unanswered = Vec::new();
    let taken: [(&str, Box<dyn Both>); 4] = [("new", Box::new(new)), ("in its handshake", Box::new(handshake)), ("past its handshake", Box::new(greeted)), ("kept", Box::new(kept))];
    for (what, mut io) in taken {
        let _ = io.write_all(ASK).await;
        let got = rest(&mut io).await;
        if !(got.starts_with("HTTP/1.1 200") && got.to_lowercase().contains("connection: close") && got.ends_with("answer")) {
            unanswered.push((what, got));
        }
    }
    assert!(unanswered.is_empty(), "closed without an answer: {unanswered:?}");
    tokio::time::timeout(Duration::from_secs(5), stop).await.expect("a silent connection doesn't hold it up for long").unwrap();
}

/// A stop closes a silent connection without a reset, though a request crosses the close: it waits
/// for the client to close it too, and no longer.
#[tokio::test]
async fn a_stop_closes_a_silent_connection_without_a_reset() {
    let (addr, c, drain) = serving(axum::Router::new().route("/", get(|| async { "answer" }))).await;
    let mut kept = kept_open(addr, &c).await;
    let stop = tokio::spawn(async move { drain.stop(Duration::ZERO, Duration::ZERO, async {}).await });
    let mut buf = [0; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), kept.read(&mut buf)).await.expect("closed").unwrap();
    assert_eq!(n, 0, "nothing was asked");
    // A reset comes back for the first of these, and fails the next.
    kept.write_all(ASK).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!stop.is_finished(), "the stop is over before the client closed");
    kept.shutdown().await.expect("no reset");
    tokio::time::timeout(Duration::from_millis(500), stop).await.expect("over once the client closed").unwrap();
    assert!(kept.get_ref().0.take_error().unwrap().is_none(), "no reset");
}

/// At the end of a stop each connection is read before it's closed: what had arrived is answered.
#[tokio::test]
async fn a_stop_answers_what_arrived_before_it_closed() {
    let (addr, c, drain) = serving(axum::Router::new().route("/", get(|| async { "answer" }))).await;
    let mut kept = Vec::new();
    for _ in 0..40 {
        kept.push(kept_open(addr, &c).await);
    }
    for io in &mut kept {
        io.write_all(ASK).await.unwrap();
    }
    // (One thread runs the client and the node: this keeps the node from reading.)
    std::thread::sleep(Duration::from_millis(20));
    drain.close();
    let mut unanswered = 0;
    for io in &mut kept {
        unanswered += usize::from(!rest(io).await.ends_with("answer"));
    }
    assert_eq!(unanswered, 0, "of {}", kept.len());
}

/// The clients of a protocol with several requests on one connection, on a node that leaves: whatever was read is answered, and then the
/// connection ends in order, though the client goes on sending until it hears of it. Also when whoever serves it ends it by itself then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_ends_connections_with_several_requests_after_the_last_answer() {
    const ANSWER: usize = 20_000;
    let cert = roll_edge::tls::self_signed(&["db.roll.test".to_string()]).unwrap();
    let store = CertStore::new();
    store.install(&cert.parse().unwrap());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let (drain, taken) = (Drain::new(), Arc::new(AtomicUsize::new(0)));
    let opts = ListenOptions { ends: Ends::Several, ..Default::default() };
    let (count, leaves) = (taken.clone(), drain.clone());
    let accepted = Arc::new(AtomicUsize::new(0));
    tokio::spawn(roll_edge::listener::serve_tls(l, roll_edge::tls::server_config(store, &[]), opts, drain.clone(), move |s, _| {
        let (count, leaves, by_itself) = (count.clone(), leaves.clone(), accepted.fetch_add(1, Ordering::SeqCst).is_multiple_of(2));
        async move {
            // Reads on while it answers, each request 20 ms after it came.
            let (mut from, mut to) = tokio::io::split(s);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let answers = tokio::spawn(async move {
                while let Some(at) = rx.recv().await {
                    tokio::time::sleep_until(at).await;
                    to.write_all(&[b'!'; ANSWER]).await.unwrap();
                    to.flush().await.unwrap();
                }
                let _ = to.shutdown().await;
            });
            let reads = async {
                while from.read_exact(&mut [0; 10]).await.is_ok() {
                    count.fetch_add(1, Ordering::SeqCst);
                    tx.send(tokio::time::Instant::now() + Duration::from_millis(20)).unwrap();
                }
            };
            tokio::select! {
                () = reads => {}
                () = leaves.refusing(), if by_itself => {}
            }
            drop(tx);
            answers.await.unwrap();
        }
    }));
    let c = connector(&[leaf(&cert)], None);
    let mut clients = Vec::new();
    for _ in 0..20 {
        // With twelve requests open it needs almost two seconds for what is on its way when the connection ends.
        let tcp = tokio::net::TcpSocket::new_v4().unwrap();
        tcp.set_recv_buffer_size(8 << 10).unwrap();
        let tcp = tcp.connect(addr).await.unwrap();
        let (mut answers, mut asks) = tokio::io::split(c.connect(ServerName::try_from("db.roll.test").unwrap(), tcp).await.unwrap());
        let free = Arc::new(tokio::sync::Semaphore::new(12));
        let may = free.clone();
        let sends = tokio::spawn(async move {
            loop {
                may.acquire().await.unwrap().forget();
                if asks.write_all(&[b'?'; 10]).await.is_err() || asks.flush().await.is_err() {
                    return;
                }
            }
        });
        clients.push(tokio::spawn(async move {
            let (mut got, mut b) = (0, [0; 4096]);
            let end = loop {
                match answers.read(&mut b).await {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        free.add_permits((got + n) / ANSWER - got / ANSWER);
                        got += n;
                    }
                    Err(e) => break Err(e.to_string()),
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            };
            sends.abort();
            (got, end)
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    drain.stop(Duration::ZERO, Duration::ZERO, async {}).await;
    let mut got = 0;
    for client in clients {
        let (bytes, end) = client.await.unwrap();
        assert_eq!(end, Ok(()));
        got += bytes;
    }
    assert_eq!(got, taken.load(Ordering::SeqCst) * ANSWER);
}

/// The clients of a protocol that the edge only carries, on a node that leaves: each ends between two commands, in order (TLS's
/// close_notify, no reset), and none that was passed on goes without its answer.
#[tokio::test]
async fn a_stop_ends_carried_connections_between_two_commands() {
    let cert = roll_edge::tls::self_signed(&["db.roll.test".to_string()]).unwrap();
    let store = CertStore::new();
    store.install(&cert.parse().unwrap());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let (drain, unanswered) = (Drain::new(), Arc::new(AtomicUsize::new(0)));
    let opts = ListenOptions { ends: Ends::Quiet, ..Default::default() };
    let count = unanswered.clone();
    tokio::spawn(roll_edge::listener::serve_tls(l, roll_edge::tls::server_config(store, &[]), opts, drain.clone(), move |mut s, _| {
        let count = count.clone();
        async move {
            while let Ok(n) = s.read_u8().await {
                count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1)).await;
                if s.write_all(&[n; 3000]).await.is_err() || s.flush().await.is_err() {
                    return;
                }
                count.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }));
    let c = connector(&[leaf(&cert)], None);
    let mut clients = Vec::new();
    for _ in 0..20 {
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut io = c.connect(ServerName::try_from("db.roll.test").unwrap(), tcp).await.unwrap();
        clients.push(tokio::spawn(async move {
            let mut answer = [0; 3000];
            loop {
                // (Its command may cross the end, and then nobody has taken it.)
                let _ = io.write_all(b"?").await;
                match io.read_exact(&mut answer[..1]).await {
                    Ok(_) => {}
                    Err(e) => return (e.to_string(), io.read(&mut [0; 1]).await, io.get_ref().0.take_error().unwrap()),
                }
                io.read_exact(&mut answer[1..]).await.expect("the rest of an answer that began");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = std::time::Instant::now();
    drain.stop(Duration::ZERO, Duration::ZERO, async {}).await;
    assert!(began.elapsed() < Duration::from_secs(10), "nobody was left for the end");
    assert_eq!(unanswered.load(Ordering::SeqCst), 0);
    for client in clients {
        let (how, then, reset) = client.await.unwrap();
        // (Without the close_notify, rustls says "peer closed connection without sending TLS close_notify".)
        assert!(!how.contains("close_notify") && matches!(then, Ok(0)) && reset.is_none(), "{how}, {then:?}, {reset:?}");
    }
}

/// What asks for something to be done is answered however long it takes, within the time a stop has. So is an answer
/// under way. An event stream isn't waited for, nor is a read that hasn't begun its answer.
#[tokio::test]
async fn a_stop_waits_for_what_was_asked_to_be_done() {
    let go = Arc::new(tokio::sync::Notify::new());
    let slow = |go: Arc<tokio::sync::Notify>| async move {
        go.notified().await;
        "answer"
    };
    let api = axum::Router::new()
        .route("/", get(|| async { "answer" }).post({
            let go = go.clone();
            move || slow(go)
        }))
        .route("/never", get(std::future::pending::<&'static str>))
        .route("/events", get(|| async { ([("content-type", "text/event-stream")], axum::body::Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>("data: 1\n\n")]).chain(futures_util::stream::pending()))) }));
    let from: SocketAddr = "203.0.113.7:1".parse().unwrap();
    let asking = async |addr: SocketAddr, c: &TlsConnector, what: &str| {
        let mut io = tls_connect(addr, from, "api.roll.test", c).await;
        io.write_all(format!("{what} HTTP/1.1\r\nHost: api.roll.test\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
        io
    };
    // (More than the few seconds every connection gets.)
    let long = Duration::from_secs(6);

    let (addr, c, drain) = serving(api.clone()).await;
    let _events = asking(addr, &c, "GET /events").await;
    let _never = asking(addr, &c, "GET /never").await;
    let mut post = asking(addr, &c, "POST /").await;
    drop(kept_open(addr, &c).await);
    let stop = tokio::spawn(async move { drain.stop(Duration::ZERO, Duration::from_secs(20), async {}).await });
    tokio::time::sleep(long).await;
    assert!(!stop.is_finished(), "the stop is over before its answer");
    go.notify_one();
    let got = rest(&mut post).await;
    assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("answer"), "{got}");
    tokio::time::timeout(Duration::from_secs(2), stop).await.expect("over with the last answer").unwrap();

    // No longer than it has.
    let (addr, c, drain) = serving(api).await;
    let _post = asking(addr, &c, "POST /").await;
    drop(kept_open(addr, &c).await);
    let began = std::time::Instant::now();
    tokio::time::timeout(long + Duration::from_secs(3), drain.stop(Duration::ZERO, long, async {})).await.expect("no longer than it has");
    assert!(began.elapsed() >= long);
}

/// A stop waits for the answers under way (the process ends after it, and would cut them), and no
/// longer. Their connections close behind them, whatever their head said. A WebSocket goes on until
/// then.
#[tokio::test]
async fn a_stop_waits_for_the_answers_under_way() {
    let [ready, go, end] = std::array::from_fn(|_| Arc::new(tokio::sync::Notify::new()));
    let api = axum::Router::new()
        .route("/events", get({
            let end = end.clone();
            move || async move {
                let last = async move {
                    end.notified().await;
                    Ok("last")
                };
                axum::body::Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>("first")]).chain(futures_util::stream::once(last)))
            }
        }))
        .route("/", get({
            let (ready, go) = (ready.clone(), go.clone());
            move || async move {
                ready.notify_one();
                go.notified().await;
                "answer"
            }
        }))
        .route("/ws", get(|ws: axum::extract::ws::WebSocketUpgrade| async move {
            ws.on_upgrade(|mut s| async move {
                while let Some(Ok(m)) = s.recv().await {
                    if s.send(m).await.is_err() {
                        break;
                    }
                }
            })
        }));
    let (addr, c, drain) = serving(api).await;
    let from: SocketAddr = "203.0.113.7:1".parse().unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async("wss://api.roll.test/ws", tls_connect(addr, from, "api.roll.test", &c).await).await.unwrap();
    let mut slow = tls_connect(addr, from, "api.roll.test", &c).await;
    slow.write_all(ASK).await.unwrap();
    ready.notified().await;
    let mut events = tls_connect(addr, from, "api.roll.test", &c).await;
    events.write_all(b"GET /events HTTP/1.1\r\nHost: api.roll.test\r\n\r\n").await.unwrap();
    let mut head = [0; 4096];
    let n = events.read(&mut head).await.unwrap();
    let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
    assert!(head.starts_with("http/1.1 200") && !head.contains("connection: close"), "{head}");

    let stop = tokio::spawn(async move { drain.stop(Duration::ZERO, Duration::ZERO, async {}).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!stop.is_finished(), "the stop is over with an answer under way");
    ws.send(tokio_tungstenite::tungstenite::Message::text("ping")).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(got.into_text().unwrap().as_str(), "ping");
    // An event stream the server ends: a browser would ask for the next one on its connection.
    end.notify_one();
    let got = tokio::time::timeout(Duration::from_secs(1), rest(&mut events)).await.expect("closed behind its answer");
    assert!(got.contains("last") && got.ends_with("0\r\n\r\n"), "{got}");
    go.notify_one();
    let got = rest(&mut slow).await;
    assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("answer"), "{got}");
    tokio::time::timeout(Duration::from_secs(1), stop).await.expect("over with the last answer").unwrap();
}

#[tokio::test]
async fn a_spliced_connection_reaches_the_owner_with_its_first_bytes() {
    use roll_edge::splice::{Handlers, Hop, Signer, connect, connect_asking};
    let signer = Signer::new("cluster-secret-0123456789").unwrap();
    let handlers = Handlers::default();
    // The owner's product: everything it reads, said back with what it was told.
    handlers.register(
        "echo",
        Arc::new(|mut io, hop: Hop| {
            Box::pin(async move {
                let mut got = Vec::new();
                let _ = io.read_to_end(&mut got).await;
                let reply = format!("{} {} {:?}: {}", hop.tenant, hop.client, hop.sni, String::from_utf8_lossy(&got));
                let _ = io.write_all(reply.as_bytes()).await;
                let _ = io.shutdown().await;
            })
        }),
    );
    // One that says something before its answer to who waits for that.
    handlers.register_saying(
        "says",
        Arc::new(|mut io, _, asks| {
            Box::pin(async move {
                let _ = io.write_u8(u8::from(asks)).await;
                let _ = io.shutdown().await;
            })
        }),
    );
    let owner = format!("http://{}", spawn_router(roll_edge::splice::router(signer.clone(), handlers)).await);
    let hop = Hop { product: "echo".into(), tenant: "t1".into(), client: "203.0.113.9:5000".parse().unwrap(), sni: Some("t1.redis.r1.roll.test".into()), login: None, hops: 0 };

    let mut there = connect(&owner, &signer, &hop).await.unwrap();
    there.write_all(b"AUTH t1\r\n").await.unwrap();
    there.write_all(b"PING\r\n").await.unwrap();
    there.shutdown().await.unwrap();
    let mut got = String::new();
    there.read_to_string(&mut got).await.unwrap();
    assert_eq!(got, "t1 203.0.113.9:5000 Some(\"t1.redis.r1.roll.test\"): AUTH t1\r\nPING\r\n");

    // Both ends know whether it does, also when one of them is from before that.
    assert!(!connect_asking(&owner, &signer, &hop).await.unwrap().1);
    let saying = Hop { product: "says".into(), ..hop.clone() };
    let (mut there, says) = connect_asking(&owner, &signer, &saying).await.unwrap();
    assert!(says && there.read_u8().await.unwrap() == 1);
    assert_eq!(connect(&owner, &signer, &saying).await.unwrap().read_u8().await.unwrap(), 0);

    // A hop signed with another secret, or for a product the owner doesn't serve, is refused.
    let wrong = Signer::new("another-secret-0123456789").unwrap();
    assert!(connect(&owner, &wrong, &hop).await.unwrap_err().to_string().contains("403"));
    let unknown = Hop { product: "nope".into(), ..hop };
    assert!(connect(&owner, &signer, &unknown).await.unwrap_err().to_string().contains("404"));
}

/// A machine that is gone says nothing: neither to a connection attempt, nor to a hop on a connection it still took.
/// Whoever has the client hears that soon, and can ask for the owner again. (Without a limit of its own it would be after two minutes or more, by
/// the kernel's: so there's time here for a machine that is busy.)
#[tokio::test]
async fn an_owner_that_doesnt_answer_is_waited_for_only_shortly() {
    use roll_edge::splice::{Hop, Signer, connect};
    let signer = Signer::new("cluster-secret-0123456789").unwrap();
    let hop = Hop { product: "echo".into(), tenant: "t1".into(), client: "203.0.113.9:5000".parse().unwrap(), sni: None, login: None, hops: 0 };
    let waits = async |to: std::net::SocketAddr| {
        let began = std::time::Instant::now();
        let e = connect(&format!("http://{to}"), &signer, &hop).await.unwrap_err();
        (e.kind(), began.elapsed())
    };

    // Nobody accepts here, and its queue is full: from then on it doesn't answer.
    let full = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    full.bind(&"127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap().into()).unwrap();
    full.listen(0).unwrap();
    let to = full.local_addr().unwrap().as_socket().unwrap();
    let mut queue = vec![];
    while let Ok(c) = tokio::time::timeout(Duration::from_millis(300), tokio::net::TcpStream::connect(to)).await {
        queue.push(c.unwrap());
        assert!(queue.len() < 5000, "its queue is never full");
    }
    let (kind, took) = waits(to).await;
    assert!(kind == std::io::ErrorKind::TimedOut && took < Duration::from_secs(20), "{kind:?} after {took:?}");

    // This one is connected to, and says nothing.
    let mute = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (kind, took) = waits(mute.local_addr().unwrap()).await;
    assert!(kind == std::io::ErrorKind::TimedOut && took < Duration::from_secs(30), "{kind:?} after {took:?}");
}

/// A client that doesn't sign in loses its connection when its time is over, or when others need the place and its address has the most
/// of them; one that has signed in keeps it.
#[tokio::test]
async fn who_has_not_signed_in_has_a_place_for_a_while() {
    let cert = roll_edge::tls::self_signed(&["db.roll.test".to_string()]).unwrap();
    let store = CertStore::new();
    store.install(&cert.parse().unwrap());
    let l = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let opts = ListenOptions { places: 4, signs_in: Some(Duration::from_secs(3)), ..Default::default() };
    // It signs in with an `s`; and answers.
    tokio::spawn(roll_edge::listener::serve_tls(l, roll_edge::tls::server_config(store, &[]), opts, Drain::new(), |mut s, _| async move {
        let place = s.place().expect("the edge gives one");
        while let Ok(b) = s.read_u8().await {
            if b == b's' {
                place.signed_in();
            }
            let _ = s.write_all(&[b]).await;
            let _ = s.flush().await;
        }
    }));
    let c = connector(&[leaf(&cert)], None);
    let connect = |from: &'static str, says: u8| {
        let c = c.clone();
        async move {
            let sock = tokio::net::TcpSocket::new_v4().unwrap();
            sock.bind(format!("{from}:0").parse().unwrap()).unwrap();
            let tcp = sock.connect(format!("127.0.0.1:{port}").parse().unwrap()).await.unwrap();
            let mut io = c.connect(ServerName::try_from("db.roll.test").unwrap(), tcp).await.unwrap();
            io.write_all(&[says]).await.unwrap();
            assert_eq!(io.read_u8().await.unwrap(), says);
            io
        }
    };
    let ends = |mut io: tokio_rustls::client::TlsStream<TcpStream>| async move { io.read_u8().await.is_err() };
    let soon = Duration::from_millis(500);
    // Signed in, and more of them than there are places.
    let mut signed = Vec::new();
    for _ in 0..6 {
        signed.push(connect("127.0.0.1", b's').await);
    }
    let began = std::time::Instant::now();
    let honest = connect("127.0.0.2", b'?').await;
    let mut crowd = Vec::new();
    for _ in 0..3 {
        crowd.push(connect("127.0.0.3", b'?').await);
    }
    crowd.push(connect("127.0.0.4", b'?').await);
    // One of the crowd made room for the newcomer.
    let mut there = Vec::new();
    for mut io in crowd.drain(..3) {
        if !matches!(tokio::time::timeout(soon / 2, io.read_u8()).await, Ok(Err(_))) {
            there.push(io);
        }
    }
    assert_eq!(there.len(), 2);
    crowd.extend(there);
    let honest = tokio::spawn(ends(honest));
    tokio::time::sleep(soon).await;
    assert!(!honest.is_finished() && began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    // Until their time is over.
    for io in crowd {
        assert!(tokio::time::timeout(Duration::from_secs(5), ends(io)).await.unwrap());
    }
    assert!(tokio::time::timeout(Duration::from_secs(5), honest).await.unwrap().unwrap());
    for io in &mut signed {
        io.write_all(b"x").await.unwrap();
        assert_eq!(io.read_u8().await.unwrap(), b'x');
    }
}
