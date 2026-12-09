//! `rolld supervise`: a fleet node swapping rolld for another build without its task being
//! replaced (deploy/cloud/README.md, "Swaps"). The source is a directory laid out as the bucket is;
//! a "release" is a small script that runs this rolld, so each one reports its own tag as
//! `/v1/info`'s commit (the supervisor sets `ROLL_COMMIT`). Every child runs on one node alone
//! (the memory backend): what's under test is the supervisor and the handover, not the cluster's.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio_rustls::rustls;

/// The supervisor's protocol (src/supervise.rs, `PROTOCOL`).
const PROTOCOL: &str = "roll-swap-protocol-1";
/// The image's own build: what runs until the fleet's desired release names another.
const IMAGE: &str = "image";

struct Node {
    child: Child,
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
    let dir = source.join("fleet");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("release.json"), json!({ "image": IMAGE, "serve": serve, "next": next }).to_string()).unwrap();
}

fn report(source: &Path) -> Value {
    std::fs::read(source.join("fleet/nodes/local/rolld.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

/// The supervisor on a loopback API port of its own (and the listeners `share` names), `products`
/// on, `env` on top, reading `dir/source`.
async fn start(dir: &Path, products: &str, share: &str, env: &[(&str, String)]) -> Node {
    let source = dir.join("source");
    std::fs::create_dir_all(&source).unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let addr_file = dir.join("supervisor.json");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
    cmd.arg("supervise").arg("rolld");
    cmd.env_clear()
        .env("PATH", &bin)
        .env("RUST_LOG", "info")
        .env("ROLL_SWAP_SOURCE", &source)
        .env("ROLL_SWAP_SHARE", format!("ROLL_API=127.0.0.1:0{share}"))
        .env("ROLL_SWAP_SLOT_PORTS", "0,0")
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
    let mut child = cmd.spawn().unwrap();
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
    let node = Node { child, dir: dir.to_path_buf(), source, api, shared };
    node.wait("the image's build to serve", |r| r["serving"] == IMAGE && r["serving_ready"] == true).await;
    node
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
            let r = report(&self.source);
            if ok(&r) {
                return r;
            }
            assert!(started.elapsed() < Duration::from_secs(120), "waited 120s for {what}; last report {r}\n{}", tail(&self.dir));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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

/// `GET /v1/info` through the edge's HTTPS listener, on a new connection: the commit answering.
async fn https_info(port: u16, roots: Arc<rustls::RootCertStore>) -> Result<String, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| format!("connect: {e}"))?;
    let name = rustls::pki_types::ServerName::try_from("api.roll.localhost").unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.map_err(|e| format!("TLS: {e}"))?;
    tls.write_all(b"GET /v1/info HTTP/1.1\r\nHost: api.roll.localhost\r\nConnection: close\r\n\r\n").await.map_err(|e| format!("write: {e}"))?;
    let mut out = Vec::new();
    tls.read_to_end(&mut out).await.map_err(|e| format!("read: {e}"))?;
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| format!("no answer: {text:?}"))?;
    if !head.starts_with("HTTP/1.1 200") {
        return Err(head.lines().next().unwrap_or_default().to_string());
    }
    Ok(commit_of(body))
}

/// A deploy, on a node with the edge on as on the fleet (every product but Postgres): `next`
/// stages the build beside the one serving, `serve` hands over. Every request made meanwhile,
/// each on a new connection, is answered: the API's, HTTPS through the edge, and `/healthz` (the
/// load balancer's check, never failing), by the old build first and the new one last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_to_another_build_fails_no_request() {
    // Two rustls providers are linked (the stream client brings aws-lc-rs): pick one.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let certs = dir.path().join("certs");
    let edge = [
        ("ROLL_EDGE", "1".to_string()),
        // Each child's own API (`--cluster-listen`) is on every interface, as on the fleet.
        ("ROLL_ADMIN_TOKEN", "swap-test-admin-token-0123456789abcdef".into()),
        ("ROLL_EDGE_DOMAIN", "roll.localhost".into()),
        ("ROLL_EDGE_SITE_DOMAIN", "rollsite.test".into()),
        ("ROLL_EDGE_REGION", "r1".into()),
        ("ROLL_EDGE_CERT_DIR", certs.display().to_string()),
        ("ROLL_QUEUES_USER", "roll-admin".into()),
        ("ROLL_QUEUES_PASSWORD", "swap-test-queues-password".into()),
    ];
    let node = start(dir.path(), "redis,streams,tasks,storage,nosql,queues,code,search", ",ROLL_EDGE_HTTPS=127.0.0.1:0", &edge).await;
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
    let tls = hammer("https", stop.clone(), failed.clone(), move || https_info(https_port, roots.clone()));

    desire(&node.source, IMAGE, Some("new"));
    node.wait("the new build to be staged and ready", |r| r["staged"] == "new" && r["staged_ready"] == true).await;
    // Staged, it shares the sockets and answers some requests too; the old one still serves.
    assert_eq!(report(&node.source)["serving"], IMAGE);
    desire(&node.source, "new", None);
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

/// A rollback: `serve` naming the build before, which the node kept on disk, so it comes back
/// with the release gone from the source.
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
}
