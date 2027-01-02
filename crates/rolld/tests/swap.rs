//! `rolld supervise`: a fleet node swapping rolld for another build without its task being
//! replaced (deploy/cloud/README.md, "Swaps"). The source is a directory laid out as the bucket is;
//! a "release" is a small script that runs this rolld, so each one reports its own tag as
//! `/v1/info`'s commit (the supervisor sets `ROLL_COMMIT`). Every child runs on its node alone
//! (the memory backend): what's under test is the supervisors, the record that moves them, and the
//! handover, not the cluster's. Two nodes share one source as the fleet shares the bucket; the
//! test writes the record as deploy.sh does.

use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::rustls;

/// The supervisor's protocol (src/supervise.rs, `PROTOCOL`).
const PROTOCOL: &str = "roll-swap-protocol-2";
/// The image's own build: what runs until the fleet's desired release names another.
const IMAGE: &str = "image";

struct Node {
    child: Child,
    id: String,
    dir: PathBuf,
    source: PathBuf,
    api: String,
    /// The shared listeners' addresses, by variable (`ROLL_API`, …).
    shared: Value,
}

impl Drop for Node {
    fn drop(&mut self) {
        // The supervisor's children go with it: SIGTERM, which it forwards.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && self.child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// `releases/<tag>/` in `source`: a script running `body`, and its manifest (written last).
fn release(source: &Path, tag: &str, body: &str) {
    let dir = source.join("releases").join(tag);
    std::fs::create_dir_all(&dir).unwrap();
    let script = format!("#!/bin/sh\n{body}\n");
    std::fs::write(dir.join("rolld"), &script).unwrap();
    let manifest = json!({ "tag": tag, "committed_at": "2026-12-09T00:00:00Z", "protocol": PROTOCOL, "files": { "rolld": sha256(script.as_bytes()) } });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

/// A release that is this rolld.
fn rolld_release(source: &Path, tag: &str) {
    release(source, tag, &format!("exec '{}' \"$@\"", env!("CARGO_BIN_EXE_rolld")));
}

fn desire(source: &Path, serve: &str, next: Option<&str>) {
    record(source, json!({ "image": IMAGE, "serve": serve, "next": next }));
}

/// fleet/release.json, with a new id (deploy.sh's `put_record`).
fn record(source: &Path, mut r: Value) {
    static ID: AtomicUsize = AtomicUsize::new(0);
    r["id"] = json!(format!("r{}", ID.fetch_add(1, Ordering::SeqCst)));
    let dir = source.join("fleet");
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = dir.join("release.json.tmp");
    std::fs::write(&tmp, r.to_string()).unwrap();
    std::fs::rename(&tmp, dir.join("release.json")).unwrap();
}

fn report_of(source: &Path, node: &str) -> Value {
    std::fs::read(source.join(format!("fleet/nodes/{node}/rolld.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

fn report(source: &Path) -> Value {
    report_of(source, "local")
}

/// The supervisor of node `local` on a loopback API port of its own (and the listeners `share`
/// names), `products` on, `env` on top, reading `dir/source`.
async fn start(dir: &Path, products: &str, share: &str, env: &[(&str, String)]) -> Node {
    let source = dir.join("source");
    start_node(dir, &source, "local", products, share, env).await
}

/// The supervisor of node `id`, as [`start`], reading `source`.
async fn start_node(dir: &Path, source: &Path, id: &str, products: &str, share: &str, env: &[(&str, String)]) -> Node {
    let mut child = spawn_supervisor(dir, source, id, products, share, env);
    let source = source.to_path_buf();
    let addr_file = dir.join("supervisor.json");
    let started = Instant::now();
    let shared: Value = loop {
        if let Ok(b) = std::fs::read(&addr_file) {
            break serde_json::from_slice(&b).unwrap();
        }
        assert!(child.try_wait().unwrap().is_none(), "the supervisor exited:\n{}", tail(dir));
        assert!(started.elapsed() < Duration::from_secs(60), "the supervisor didn't listen:\n{}", tail(dir));
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let api = format!("http://{}", shared["ROLL_API"].as_str().unwrap());
    let node = Node { child, id: id.to_string(), dir: dir.to_path_buf(), source, api, shared };
    node.wait("a build to serve", |r| r["serving_ready"] == true).await;
    node
}

fn spawn_supervisor(dir: &Path, source: &Path, id: &str, products: &str, share: &str, env: &[(&str, String)]) -> Child {
    std::fs::create_dir_all(source).unwrap();
    std::fs::create_dir_all(dir).unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let addr_file = dir.join("supervisor.json");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
    cmd.arg("supervise").arg("rolld");
    cmd.env_clear()
        .env("PATH", &bin)
        .env("RUST_LOG", "info")
        .env("ROLL_SWAP_SOURCE", source)
        .env("ROLL_NODE_ID", id)
        .env("ROLL_SWAP_SHARE", format!("ROLL_API=127.0.0.1:0{share}"))
        .env("ROLL_SWAP_SLOT_PORTS", "0,0,0")
        .env("ROLL_SWAP_HOME", dir.join("data"))
        .env("ROLL_SWAP_ADDR_FILE", &addr_file)
        .env("ROLL_SWAP_POLL_MS", "100")
        .env("ROLL_SWAP_READY_TIMEOUT", "60")
        .env("ROLL_COMMIT", IMAGE)
        .env("ROLL_PRODUCTS", products)
        .env("ROLL_APPS_METADATA_CHECK", "0")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdout(std::fs::File::create(dir.join("supervisor.log")).unwrap())
        .stderr(std::fs::File::create(dir.join("supervisor.stderr")).unwrap())
        .stdin(Stdio::null());
    cmd.spawn().unwrap()
}

fn tail(dir: &Path) -> String {
    let text = std::fs::read_to_string(dir.join("supervisor.stderr")).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(80)..].join("\n")
}

impl Node {
    async fn wait(&self, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            let r = report_of(&self.source, &self.id);
            if ok(&r) {
                return r;
            }
            assert!(started.elapsed() < Duration::from_secs(120), "waited 120s for {} {what}; last report {r}\n{}", self.id, tail(&self.dir));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Which builds answer 40 requests in a row, each on a new connection.
    async fn answering(&self) -> std::collections::BTreeSet<String> {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..40 {
            seen.insert(self.commit().await);
        }
        seen
    }

    /// `/v1/info`'s commit, on a new connection.
    async fn commit(&self) -> String {
        let http = reqwest::Client::builder().pool_max_idle_per_host(0).build().unwrap();
        let info: Value = http.get(format!("{}/v1/info", self.api)).send().await.unwrap().json().await.unwrap();
        info["commit"].as_str().unwrap_or_default().to_string()
    }
}

/// `probe` about a hundred times a second, each on a new connection (each leaves a port in
/// TIME_WAIT), until `stop`: how many failed, and what answered (a build's commit), in order.
fn hammer<F, Fut>(what: &'static str, stop: Arc<AtomicBool>, failed: Arc<AtomicUsize>, probe: F) -> tokio::task::JoinHandle<Vec<String>>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<String, String>> + Send,
{
    tokio::spawn(async move {
        let mut seen: Vec<String> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
            match probe().await {
                Ok(c) if seen.last() != Some(&c) => seen.push(c),
                Ok(_) => {}
                Err(e) => {
                    eprintln!("{what}: {e}");
                    failed.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        seen
    })
}

/// `GET <path>` on a new connection: its body, if the answer is a 200.
async fn get(http: &reqwest::Client, url: String) -> Result<String, String> {
    let r = http.get(url).send().await.map_err(|e| format!("{e:?}"))?;
    let status = r.status();
    let body = r.text().await.map_err(|e| format!("{e:?}"))?;
    if status.is_success() { Ok(body) } else { Err(format!("{status}: {body}")) }
}

fn commit_of(body: &str) -> String {
    serde_json::from_str::<Value>(body).ok().and_then(|v| v["commit"].as_str().map(String::from)).unwrap_or_default()
}

/// A new connection to the edge's HTTPS listener, its TLS handshake done.
async fn https(port: u16, roots: Arc<rustls::RootCertStore>) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| format!("connect: {e}"))?;
    let name = rustls::pki_types::ServerName::try_from("api.roll.localhost").unwrap();
    tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.map_err(|e| format!("TLS: {e}"))
}

/// `GET /v1/info` on `io`, up to the end of the connection (`header` may ask for it): the commit
/// answering.
async fn info_on(mut io: impl AsyncRead + AsyncWrite + Unpin, header: &str) -> Result<String, String> {
    io.write_all(format!("GET /v1/info HTTP/1.1\r\nHost: api.roll.localhost\r\n{header}\r\n").as_bytes()).await.map_err(|e| format!("write: {e}"))?;
    let mut out = Vec::new();
    io.read_to_end(&mut out).await.map_err(|e| format!("read: {e}"))?;
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| format!("no answer: {text:?}"))?;
    if !head.starts_with("HTTP/1.1 200") {
        return Err(head.lines().next().unwrap_or_default().to_string());
    }
    Ok(commit_of(body))
}

/// The same over HTTP/2, which `tcp` hasn't started yet.
async fn http2_info_on(tcp: tokio::net::TcpStream) -> Result<String, String> {
    let (mut send, conn) = hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), hyper_util::rt::TokioIo::new(tcp)).await.map_err(|e| format!("HTTP/2: {e}"))?;
    tokio::spawn(conn);
    let req = hyper::Request::get("http://api.roll.localhost/v1/info").body(http_body_util::Empty::<bytes::Bytes>::new()).unwrap();
    let body = send.send_request(req).await.map_err(|e| format!("{e:?}"))?.into_body();
    let body = http_body_util::BodyExt::collect(body).await.map_err(|e| format!("{e:?}"))?.to_bytes();
    Ok(commit_of(&String::from_utf8_lossy(&body)))
}

/// `io` once it had an answer and stays open, as a proxy keeps it.
async fn kept<S: AsyncRead + AsyncWrite + Unpin>(mut io: S) -> S {
    io.write_all(b"GET /v1/info HTTP/1.1\r\nHost: api.roll.localhost\r\n\r\n").await.unwrap();
    let (mut got, mut buf) = (Vec::new(), [0; 4096]);
    while !got.ends_with(b"}") {
        let n = io.read(&mut buf).await.unwrap();
        assert!(n > 0, "kept open: {}", String::from_utf8_lossy(&got));
        got.extend_from_slice(&buf[..n]);
    }
    io
}

const FLEET: &str = "redis,streams,tasks,storage,nosql,queues,code,search";
const ADMIN: &str = "swap-test-admin-token-0123456789abcdef";

fn edge_env(certs: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("ROLL_EDGE", "1".to_string()),
        // Each child's own API (`--cluster-listen`) is on every interface, as on the fleet.
        ("ROLL_ADMIN_TOKEN", ADMIN.into()),
        ("ROLL_EDGE_DOMAIN", "roll.localhost".into()),
        ("ROLL_EDGE_SITE_DOMAIN", "rollsite.test".into()),
        ("ROLL_EDGE_REGION", "r1".into()),
        ("ROLL_EDGE_CERT_DIR", certs.display().to_string()),
        ("ROLL_QUEUES_USER", "roll-admin".into()),
        ("ROLL_QUEUES_PASSWORD", "swap-test-queues-password".into()),
    ]
}

/// A node that stops: once its rolld takes no more connections, one that still comes is refused at once, while the process goes on
/// with what it has (here a connection that says nothing, for some seconds).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_stops_refuses_what_comes_too_late() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = edge_env(&dir.path().join("certs"));
    env.push(("ROLL_EDGE_DRAIN_DELAY", "1".into()));
    let mut node = start(dir.path(), "tasks", ",ROLL_EDGE_HTTPS=127.0.0.1:0", &env).await;
    let https = node.shared["ROLL_EDGE_HTTPS"].as_str().unwrap().to_string();
    let _silent = tokio::net::TcpStream::connect(&https).await.unwrap();
    unsafe { libc::kill(node.child.id() as libc::pid_t, libc::SIGTERM) };
    let began = Instant::now();
    let refused = loop {
        match tokio::time::timeout(Duration::from_secs(1), tokio::net::TcpStream::connect(&https)).await {
            Ok(Err(e)) => break e,
            _ => assert!(began.elapsed() < Duration::from_secs(60), "still taken after a minute\n{}", tail(dir.path())),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
    // (A process that ends lets go of its sockets a moment before it's gone.)
    let at = Instant::now();
    while node.child.try_wait().unwrap().is_none() {
        assert!(began.elapsed() < Duration::from_secs(60), "still there after a minute\n{}", tail(dir.path()));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("refused after {:?}, gone {:?} later", at - began, at.elapsed());
    assert!(at.elapsed() > Duration::from_secs(1), "refused only as the process went, {:?} before", at.elapsed());
}

/// A disposable, otherwise empty Postgres 18 database, shared only by these
/// nodes (deploy/cloud/README.md, "Swaps"). Run explicitly: it locks a table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs ROLL_SWAP_TEST_DATABASE"]
async fn three_swapping_nodes_share_twenty_one_sessions() {
    let url = std::env::var("ROLL_SWAP_TEST_DATABASE").unwrap();
    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(driver);
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let mut nodes = Vec::new();
    for id in ["a", "b", "c"] {
        let home = dir.path().join(id);
        let mut env = edge_env(&home.join("certs"));
        env.extend([
            ("ROLL_SYSTEM_DATABASE", url.clone()),
            ("ROLL_SYSTEM_DB_CONNECTIONS", "7".into()),
            ("TOKIO_WORKER_THREADS", "2".into()),
            ("ROLL_EDGE_DRAIN_DELAY", "0".into()),
        ]);
        nodes.push(start_node(&home, &source, id, FLEET, ",ROLL_EDGE_HTTPS=127.0.0.1:0", &env).await);
    }
    rolld_release(&source, "new");
    let http = reqwest::Client::builder().pool_max_idle_per_host(0).timeout(Duration::from_secs(3)).build().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let failures = Arc::new(AtomicUsize::new(0));
    let mut probes = Vec::new();
    for n in &nodes {
        let (h, url) = (http.clone(), format!("{}/healthz", n.api));
        probes.push(hammer("healthz", stop.clone(), failures.clone(), move || {
            let (h, url) = (h.clone(), url.clone());
            async move { get(&h, url).await }
        }));
    }
    let started = Instant::now();
    desire(&source, IMAGE, Some("new"));
    for n in &nodes {
        n.wait("staged", |r| r["staged_ready"] == true).await;
    }
    eprintln!("three children staged in {:?}", started.elapsed());
    let sessions: i64 = db.query_one("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND backend_type='client backend' AND pid<>pg_backend_pid()", &[]).await.unwrap().get(0);
    assert!((12..=21).contains(&sessions), "{sessions} client sessions with six processes live");

    // Stall only the repo listing. Another request on the same control pool
    // and a fresh health connection must both still be served on every node.
    db.batch_execute("BEGIN; LOCK TABLE code_control.repo_topics IN ACCESS EXCLUSIVE MODE").await.unwrap();
    let mut slow = Vec::new();
    for n in &nodes {
        let req = reqwest::Client::new().get(format!("{}/v1/code/repos", n.api)).bearer_auth(ADMIN);
        slow.push(tokio::spawn(req.send()));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: i64 = db.query_one("SELECT count(*) FROM pg_locks WHERE relation='code_control.repo_topics'::regclass AND NOT granted", &[]).await.unwrap().get(0);
        if waiting >= 3 {
            break;
        }
        assert!(Instant::now() < deadline, "only {waiting} blocked listings");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for n in &nodes {
        http.get(format!("{}/v1/code/owners", n.api)).bearer_auth(ADMIN).send().await.unwrap().error_for_status().unwrap();
    }
    db.batch_execute("COMMIT").await.unwrap();
    for r in slow {
        r.await.unwrap().unwrap().error_for_status().unwrap();
    }
    // At no moment of the swaps have the two processes of a node more than its seven together.
    let sampling = tokio::spawn({
        let (url, stop) = (url.clone(), stop.clone());
        async move {
            let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(driver);
            let mut most = 0i64;
            while !stop.load(Ordering::SeqCst) {
                // (Without this test's own two.)
                let row = db.query_one("SELECT count(*) - 2 FROM pg_stat_activity WHERE datname=current_database() AND backend_type='client backend'", &[]).await.unwrap();
                most = most.max(row.get(0));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            most
        }
    });
    let mut flipped = json!({});
    for n in &nodes {
        flipped[&n.id] = json!("new");
        record(&source, json!({"image": IMAGE, "serve": IMAGE, "next": "new", "nodes": flipped}));
        n.wait("switched", |r| r["serving"] == "new" && r["retiring"] == 0).await;
    }
    stop.store(true, Ordering::SeqCst);
    for probe in probes {
        assert!(!probe.await.unwrap().is_empty());
    }
    assert_eq!(failures.load(Ordering::SeqCst), 0);
    let most = sampling.await.unwrap();
    assert!(most <= 21, "{most} client sessions at some point");
}

/// A deploy, on a node with the edge on as on the fleet (every product but Postgres): `next`
/// stages the build beside the one serving, `serve` hands over. Every request made meanwhile,
/// each on a new connection, is answered: the API's, HTTPS through the edge, and `/healthz` (the
/// load balancer's check, never failing), by the old build first and the new one last. So is one
/// that comes after the switch on a connection the old build took before it, new or kept open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_to_another_build_fails_no_request() {
    // Two rustls providers are linked (the stream client brings aws-lc-rs): pick one.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let certs = dir.path().join("certs");
    let node = start(dir.path(), FLEET, ",ROLL_EDGE_HTTPS=127.0.0.1:0", &edge_env(&certs)).await;
    assert_eq!(report(&node.source)["serving"], IMAGE);
    let https_port: u16 = node.shared["ROLL_EDGE_HTTPS"].as_str().unwrap().rsplit_once(':').unwrap().1.parse().unwrap();
    let mut roots = rustls::RootCertStore::empty();
    for c in <rustls::pki_types::CertificateDer as rustls::pki_types::pem::PemObject>::pem_file_iter(certs.join("edge.crt")).unwrap() {
        roots.add(c.unwrap()).unwrap();
    }
    let roots = Arc::new(roots);
    rolld_release(&node.source, "new");

    let (stop, failed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let http = reqwest::Client::builder().pool_max_idle_per_host(0).timeout(Duration::from_secs(10)).build().unwrap();
    let (h, api) = (http.clone(), node.api.clone());
    let info = hammer("api", stop.clone(), failed.clone(), move || {
        let (h, url) = (h.clone(), format!("{api}/v1/info"));
        async move { get(&h, url).await.map(|b| commit_of(&b)) }
    });
    let (h, api) = (http.clone(), node.api.clone());
    let health = hammer("healthz", stop.clone(), failed.clone(), move || {
        let (h, url) = (h.clone(), format!("{api}/healthz"));
        async move { get(&h, url).await.map(|_| "ok".to_string()) }
    });
    let r = roots.clone();
    let tls = hammer("https", stop.clone(), failed.clone(), move || {
        let r = r.clone();
        async move { info_on(https(https_port, r).await?, "Connection: close\r\n").await }
    });

    desire(&node.source, IMAGE, Some("new"));
    node.wait("the new build to be staged and ready", |r| r["staged"] == "new" && r["staged_ready"] == true).await;
    // Staged, it's held: the old one answers everything until the switch.
    assert_eq!(report(&node.source)["serving"], IMAGE);
    let connect = || tokio::net::TcpStream::connect(node.shared["ROLL_API"].as_str().unwrap());
    let (new, new2, old) = (connect().await.unwrap(), connect().await.unwrap(), kept(connect().await.unwrap()).await);
    let (new_tls, old_tls) = (https(https_port, roots.clone()).await.unwrap(), kept(https(https_port, roots).await.unwrap()).await);
    assert_eq!(node.answering().await, [IMAGE.to_string()].into());
    desire(&node.source, "new", None);
    // It still answers on what it took. Asked at once: it closes what stays silent for 10 s (`HANDOVER_LINGER`), which a busy machine
    // can take for a few requests one after the other.
    node.wait("the switch", |r| r["serving"] == "new").await;
    let late: [_; 5] = tokio::join!(info_on(new, ""), http2_info_on(new2), info_on(old, ""), info_on(new_tls, ""), info_on(old_tls, "")).into();
    assert_eq!(late, std::array::from_fn(|_| Ok(IMAGE.to_string())), "the API's: new, HTTP/2, kept; the edge's: new, kept\n{}", tail(dir.path()));
    // And takes nothing more.
    while node.answering().await != ["new".to_string()].into() {}
    node.wait("the old build to hand over and go", |r| r["serving"] == "new" && r["staged"].is_null() && r["retiring"] == 0).await;
    // Past the handover, only the new build answers.
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, Ordering::SeqCst);
    let (info, health, tls) = (info.await.unwrap(), health.await.unwrap(), tls.await.unwrap());

    assert_eq!(failed.load(Ordering::SeqCst), 0, "requests failed during the swap\n{}", tail(dir.path()));
    for seen in [&info, &tls] {
        assert_eq!(seen.first().map(String::as_str), Some(IMAGE), "{seen:?}");
        assert_eq!(seen.last().map(String::as_str), Some("new"), "{seen:?}");
    }
    assert_eq!(health, ["ok"]);
    assert_eq!(node.commit().await, "new");
}

/// A build that can't start (it exits at once): the node goes on serving the one it had, and says
/// which build failed, so the deploy gives up before any node hands over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_that_cant_start_leaves_the_one_serving() {
    let dir = tempfile::tempdir().unwrap();
    let node = start(dir.path(), "code", "", &[]).await;
    release(&node.source, "broken", "exit 3");
    desire(&node.source, IMAGE, Some("broken"));
    let r = node.wait("the broken build to fail", |r| r["failed"] == "broken").await;
    assert!(r["error"].as_str().unwrap().contains("exited with 3"), "{r}");
    assert_eq!(r["serving"], IMAGE);
    assert!(r["staged"].is_null(), "{r}");
    assert_eq!(node.commit().await, IMAGE);
    // A release whose file isn't what its manifest says never runs.
    release(&node.source, "tampered", "exit 0");
    std::fs::write(node.source.join("releases/tampered/rolld"), "#!/bin/sh\necho tampered\n").unwrap();
    desire(&node.source, IMAGE, Some("tampered"));
    let r = node.wait("the tampered build to be refused", |r| r["failed"] == "tampered").await;
    assert!(r["error"].as_str().unwrap().contains("sha256"), "{r}");
    assert_eq!(node.commit().await, IMAGE);
}

/// A build that can't understand the policy roll has stored (a field this one doesn't know): it
/// would answer 503 to everyone, so it never says it's ready, the node goes on serving the build
/// it had, and the log says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_that_cant_read_the_policy_never_takes_over() {
    let dir = tempfile::tempdir().unwrap();
    let node = start(dir.path(), "code", "", &[("ROLL_SWAP_READY_TIMEOUT", "20".into())]).await;
    let stored = dir.path().join("stored");
    std::fs::create_dir_all(&stored).unwrap();
    let access = roll_access::Access::open(&code_sql::Target::Sqlite(stored.join("access.db")), Default::default(), Default::default(), Default::default()).unwrap();
    access.store.set_setting("policy", &json!({ "from_a_newer_roll": true })).unwrap();
    drop(access);
    // On a fleet the builds share the system database; here each has a home, so it's put there.
    release(&node.source, "unread", &format!("/bin/cp '{}'/access.db* \"$ROLL_HOME/\" && exec '{}' \"$@\"", stored.display(), env!("CARGO_BIN_EXE_rolld")));
    desire(&node.source, "unread", None);
    let r = node.wait("the build to be given up", |r| r["failed"] == "unread").await;
    assert!(r["error"].as_str().unwrap().contains("not ready after"), "{r}");
    assert_eq!((&r["serving"], node.commit().await.as_str()), (&json!(IMAGE), IMAGE), "{r}");
    let log = std::fs::read_to_string(dir.path().join("supervisor.log")).unwrap() + &tail(dir.path());
    assert!(log.contains("this server can't read roll's policy"), "{log}");
}

/// A rollback: `serve` naming the build before, which the node kept on disk, so it comes back
/// with the release gone from the source. A copy on disk that changed is never run: it's fetched
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_swaps_back_to_the_build_kept_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let node = start(dir.path(), "code", "", &[]).await;
    rolld_release(&node.source, "one");
    rolld_release(&node.source, "two");
    desire(&node.source, "one", None);
    node.wait("one to serve", |r| r["serving"] == "one" && r["retiring"] == 0).await;
    desire(&node.source, "two", None);
    node.wait("two to serve", |r| r["serving"] == "two" && r["retiring"] == 0).await;
    assert_eq!(node.commit().await, "two");

    std::fs::remove_dir_all(node.source.join("releases/one")).unwrap();
    desire(&node.source, "one", None);
    node.wait("one to serve again", |r| r["serving"] == "one" && r["retiring"] == 0).await;
    assert_eq!(node.commit().await, "one");

    // Something on the node rewrites the build it kept: it's checked against the hashes the
    // supervisor holds, and fetched again.
    let kept = dir.path().join("data/releases/rolld/two/rolld");
    std::fs::write(&kept, format!("#!/bin/sh\nROLL_COMMIT=planted exec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_rolld"))).unwrap();
    desire(&node.source, "two", None);
    node.wait("two to serve again", |r| r["serving"] == "two" && r["retiring"] == 0).await;
    assert_eq!(node.commit().await, "two");
}

/// `GET /v1/info` on a new connection to `api`: the commit answering.
fn probe_info(http: &reqwest::Client, api: &str) -> impl Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>> + Send + 'static {
    let (http, url) = (http.clone(), format!("{api}/v1/info"));
    move || {
        let (http, url) = (http.clone(), url.clone());
        Box::pin(async move { get(&http, url).await.map(|b| commit_of(&b)) })
    }
}

/// A deploy across two nodes as deploy.sh makes it: `next` stages the build on both, held; then
/// one node switches (`nodes`), and only once it has, the other. Every request to either node is
/// answered, the second node by the old build while the first already serves the new.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_nodes_switch_one_at_a_time_and_fail_no_request() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let (d1, d2) = (dir.path().join("n1"), dir.path().join("n2"));
    let (n1, n2) = tokio::join!(start_node(&d1, &source, "n1", "code", "", &[]), start_node(&d2, &source, "n2", "code", "", &[]));
    rolld_release(&source, "new");
    let (stop, failed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let http = reqwest::Client::builder().pool_max_idle_per_host(0).timeout(Duration::from_secs(10)).build().unwrap();
    let h1 = hammer("n1", stop.clone(), failed.clone(), probe_info(&http, &n1.api));
    let h2 = hammer("n2", stop.clone(), failed.clone(), probe_info(&http, &n2.api));

    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "next": "new" }));
    for n in [&n1, &n2] {
        n.wait("the new build staged, held", |r| r["staged"] == "new" && r["staged_ready"] == true).await;
    }
    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "next": "new", "nodes": { "n1": "new" } }));
    n1.wait("the switch", |r| r["serving"] == "new" && r["retiring"] == 0 && r["staged"].is_null()).await;
    // The other node still serves the old build alone, the new one held beside it.
    assert_eq!(n1.answering().await, ["new".to_string()].into());
    assert_eq!(n2.answering().await, [IMAGE.to_string()].into());
    let r = report_of(&source, "n2");
    assert!(r["serving"] == IMAGE && r["staged"] == "new", "{r}");
    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "next": "new", "nodes": { "n1": "new", "n2": "new" } }));
    n2.wait("the switch", |r| r["serving"] == "new" && r["retiring"] == 0 && r["staged"].is_null()).await;
    record(&source, json!({ "image": IMAGE, "serve": "new" }));
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, Ordering::SeqCst);
    let (s1, s2) = (h1.await.unwrap(), h2.await.unwrap());
    assert_eq!(failed.load(Ordering::SeqCst), 0, "requests failed during the swap\n{}\n{}", tail(&n1.dir), tail(&n2.dir));
    for seen in [&s1, &s2] {
        assert_eq!((seen.first().map(String::as_str), seen.last().map(String::as_str)), (Some(IMAGE), Some("new")), "{seen:?}");
    }
    for n in [&n1, &n2] {
        assert_eq!(n.wait("nothing more", |r| r["serving"] == "new" && r["staged"].is_null()).await["retiring"], 0);
    }
}

/// A rollback after one node of two has switched, as deploy.sh's `swap_back` makes it: the build
/// before starts beside the new one on the switched node, held (and the other drops the new build
/// it staged), then that node switches back when its turn comes. Both serve the build before;
/// nothing is left beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_after_a_half_done_switch_puts_every_node_back() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let (d1, d2) = (dir.path().join("n1"), dir.path().join("n2"));
    let (n1, n2) = tokio::join!(start_node(&d1, &source, "n1", "code", "", &[]), start_node(&d2, &source, "n2", "code", "", &[]));
    rolld_release(&source, "new");
    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "next": "new" }));
    for n in [&n1, &n2] {
        n.wait("the new build staged", |r| r["staged"] == "new" && r["staged_ready"] == true).await;
    }
    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "next": "new", "nodes": { "n1": "new" } }));
    n1.wait("the switch", |r| r["serving"] == "new" && r["retiring"] == 0).await;

    // An alarm: back. The record names each component that switched (`<node>/<component>`), as
    // `swap_back` writes it: the build before starts beside the new one, held, and the node goes
    // on serving the new one, poll after poll, until its entry goes.
    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "next": IMAGE, "nodes": { "n1/rolld": "new" }, "back": true }));
    n1.wait("the build before beside the new one", |r| r["serving"] == "new" && r["staged"] == IMAGE && r["staged_ready"] == true).await;
    n2.wait("the staged build dropped", |r| r["serving"] == IMAGE && r["staged"].is_null() && r["retiring"] == 0).await;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let r = report_of(&source, "n1");
        assert!(r["serving"] == "new" && r["staged"] == IMAGE && r["retiring"] == 0, "n1 switched back before its turn: {r}");
    }
    assert_eq!(n1.answering().await, ["new".to_string()].into());
    record(&source, json!({ "image": IMAGE, "serve": IMAGE, "back": true }));
    n1.wait("the switch back", |r| r["serving"] == IMAGE && r["staged"].is_null() && r["retiring"] == 0).await;
    assert_eq!(n1.commit().await, IMAGE);
    assert_eq!(n2.commit().await, IMAGE);
}

/// A node whose record names a build for its image that it can't run (gone from the source and
/// not on its disk) exits rather than serve the image's own, which the fleet left behind; ECS starts
/// it again. With the build in the source, it starts serving that one, never the image's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_never_serves_a_build_the_fleet_left() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    record(&source, json!({ "image": IMAGE, "serve": "fleet" }));
    let mut child = spawn_supervisor(dir.path(), &source, "n1", "code", "", &[]);
    let started = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "the supervisor didn't exit:\n{}", tail(dir.path()));
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(!status.success(), "{status}");
    assert!(tail(dir.path()).contains("the fleet serves fleet on this image"), "{}", tail(dir.path()));
    assert!(report_of(&source, "n1").is_null());

    rolld_release(&source, "fleet");
    std::fs::remove_file(dir.path().join("supervisor.json")).unwrap();
    let node = start_node(dir.path(), &source, "n1", "code", "", &[]).await;
    assert_eq!(report_of(&source, "n1")["serving"], "fleet");
    assert_eq!(node.commit().await, "fleet");
}

fn children(node: &Node) -> Vec<i32> {
    let out = Command::new("pgrep").arg("-P").arg(node.child.id().to_string()).output().unwrap();
    String::from_utf8(out.stdout).unwrap().split_whitespace().map(|p| p.parse().unwrap()).collect()
}

/// The serving child of `node`'s supervisor, killed as the kernel's OOM killer does.
fn kill_serving(node: &Node) {
    let pids = children(node);
    assert_eq!(pids.len(), 1, "one child serving: {pids:?}");
    unsafe { libc::kill(pids[0], libc::SIGKILL) };
}

/// When memory runs out in the middle of a swap, the kernel ends the spare, not the one serving:
/// also where rolld keeps its files in /proc from its own user (Postgres on roll's engine), its
/// supervisor included.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_process_serving_is_the_last_to_go_when_memory_runs_out() {
    if std::fs::write("/proc/self/oom_score_adj", "0").is_err() {
        eprintln!("skipped: whatever runs the tests gave them a score they may not lower");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("roll-engine");
    std::fs::write(&engine, "never started here").unwrap();
    let node = start(dir.path(), "postgres", "", &[("ROLL_PG_ENGINE", engine.display().to_string())]).await;
    rolld_release(&node.source, "new");
    let score = |pid: i32| std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj")).ok().and_then(|s| s.trim().parse::<i32>().ok());
    let old = children(&node)[0];
    assert!(unsafe { libc::geteuid() } == 0 || std::fs::read(format!("/proc/{old}/environ")).is_err(), "its files are its user's");
    desire(&node.source, IMAGE, Some("new"));
    node.wait("the new build to be staged and ready", |r| r["staged"] == "new" && r["staged_ready"] == true).await;
    let new = children(&node).into_iter().find(|p| *p != old).unwrap();
    assert_eq!((score(old), score(new)), (Some(0), Some(500)), "staged");
    desire(&node.source, "new", None);
    let (since, mut last) = (Instant::now(), None);
    while let Some(s) = score(old) {
        last = Some(s);
        assert!(since.elapsed() < Duration::from_secs(60), "the old build didn't go:\n{}", tail(dir.path()));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!((last, score(new)), (Some(1000), Some(0)), "one leaving, one serving");
}

/// A build that served well and dies is started again here, on the sockets that stayed open: a
/// request that comes meanwhile waits for it and is answered. One that dies soon after its start
/// takes the supervisor with it, so its task stops and a deploy of it is rolled back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_serving_build_that_dies_is_started_again_here() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = start(&dir.path().join("a"), "code", "", &[("ROLL_SWAP_RESTART_AFTER", "0".into())]).await;
    for _ in 0..2 {
        kill_serving(&node);
        assert_eq!(node.commit().await, IMAGE, "the request waited");
        node.wait("the build to serve again", |r| r["serving_ready"] == true).await;
    }
    assert!(node.child.try_wait().unwrap().is_none(), "the supervisor stayed");
    // It still swaps.
    rolld_release(&node.source, "next");
    desire(&node.source, "next", None);
    node.wait("the next build to serve", |r| r["serving"] == "next" && r["serving_ready"] == true).await;

    let mut young = start(&dir.path().join("b"), "code", "", &[]).await;
    kill_serving(&young);
    let started = Instant::now();
    let status = loop {
        if let Some(s) = young.child.try_wait().unwrap() {
            break s;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "the supervisor didn't exit:\n{}", tail(&young.dir));
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(status.code(), Some(137));
}
