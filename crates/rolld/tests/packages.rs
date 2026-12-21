//! roll packages in rolld (docs/packages/README.md): the registry behind rolld's gate, its callers
//! decided through roll code on every request.
//!
//! - Always: an owner token pushes an image over `/v2` and pulls it back; it's private until made
//!   public, then anyone pulls it; `/v1/packages` lists it.
//! - `ROLL_PACKAGES_DOCKER=1` (`pnpm test:packages --docker`): real clients in containers (oras
//!   pushes, pulls, attaches and discovers an artifact; helm pushes and pulls a chart).
//! - `ROLL_OCI_CONFORMANCE=1` (`pnpm test:oci-conformance`): the OCI distribution-spec
//!   conformance suite, compared with `tests/oci-conformance/expected.txt`.

mod common;

use serde_json::{Value, json};
use roll_crypto::sha2::Digest;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const ADMIN: &str = "packages-test-admin-token-0123456789abcdef";
/// Pinned by digest (tag@multi-arch index digest).
const ORAS_IMAGE: &str = "ghcr.io/oras-project/oras:v1.2.3@sha256:63266a046d1cf5ebebb1461733ed7548148f122e0d422096e177cfa70b521cb1";
const HELM_IMAGE: &str = "alpine/helm:3.19.0@sha256:aef9b56f64e866207d9591d0abd8f6d767b36aadd12edf68f8a719716d9d29c9";
/// The distribution-spec's own conformance suite (linux/amd64 only).
const CONFORMANCE_IMAGE: &str = "ghcr.io/opencontainers/distribution-spec/conformance:v1.1.1@sha256:609201aab0905b1e90ded490e5f0dbaadc9a4bef98aca4cd38ff308f588ed27a";

struct Rolld {
    child: Child,
    started: common::Started,
    api: String,
    /// The registry as containers reach it (`host:port`).
    registry: String,
    http: reqwest::Client,
    _home: tempfile::TempDir,
}

impl Drop for Rolld {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Where a container reaches this machine's loopback: Docker Desktop's name for the host, or the
/// host's own network on Linux (`docker_net`).
fn container_host() -> &'static str {
    if cfg!(target_os = "linux") { "127.0.0.1" } else { "host.docker.internal" }
}

fn docker_net() -> &'static [&'static str] {
    if cfg!(target_os = "linux") { &["--network", "host"] } else { &[] }
}

/// rolld with roll code and roll packages, its registry named for containers to reach.
async fn start() -> Rolld {
    start_with(&[]).await
}

async fn start_with(env: &[(&str, &str)]) -> Rolld {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    cmd.env_clear().env("PATH", &bin).env("RUST_LOG", "info").env("ROLL_HOME", home.path());
    cmd.env("ROLL_PRODUCTS", "code,packages").env("ROLL_ADMIN_TOKEN", ADMIN).env("ROLL_PUBLIC_HOST", container_host());
    cmd.envs(env.iter().copied());
    let started = common::on_any_port(&mut cmd, &["api"], home.path());
    let mut child = cmd.spawn().expect("rolld starts");
    let addrs = started.addrs(&mut child).await;
    let r = Rolld { child, started, api: addrs.url("api"), registry: format!("{}:{}", container_host(), addrs.port("api")), http: reqwest::Client::new(), _home: home };
    let t = Instant::now();
    while !r.http.get(format!("{}/v1/packages", r.api)).send().await.is_ok_and(|a| a.status().is_success()) {
        assert!(t.elapsed() < Duration::from_secs(60), "roll packages didn't answer: {}", r.started.tail());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r
}

fn digest(b: &[u8]) -> String {
    format!("sha256:{:x}", roll_crypto::sha2::Sha256::digest(b))
}

impl Rolld {
    async fn call(&self, method: reqwest::Method, path: &str, auth: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.api));
        if let Some(a) = auth {
            req = req.bearer_auth(a);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let a = req.send().await.unwrap();
        let status = a.status().as_u16();
        (status, a.json().await.unwrap_or(Value::Null))
    }

    /// An org `name` and its owner token.
    async fn owner(&self, name: &str) -> String {
        let (st, o) = self.call(reqwest::Method::POST, "/v1/code/owners", Some(ADMIN), Some(json!({ "name": name, "kind": "org" }))).await;
        assert!(st == 200 || st == 201, "{o}");
        let (st, t) = self.call(reqwest::Method::POST, &format!("/v1/code/owners/{name}/tokens"), Some(ADMIN), Some(json!({ "name": "ci" }))).await;
        assert!(st == 200 || st == 201, "{t}");
        t["token"].as_str().unwrap().to_string()
    }

    /// A registry token for `scope`, as `secret` (or nobody).
    async fn token(&self, secret: Option<&str>, scope: &str) -> String {
        let mut req = self.http.get(format!("{}/v2/token?scope={scope}", self.api));
        if let Some(s) = secret {
            req = req.basic_auth("ci", Some(s));
        }
        let a = req.send().await.unwrap();
        assert_eq!(a.status(), 200);
        a.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string()
    }
}

/// An owner token pushes an image and pulls it back through rolld's gate; it's private until made
/// public, then anyone pulls it; the control API lists it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_pushed_through_rolld_pulls_back_and_goes_public() {
    let r = start().await;
    let tok = r.owner("acme").await;
    let info = r.call(reqwest::Method::GET, "/v1/packages", None, None).await.1;
    assert_eq!(info["host"], json!(r.registry), "{info}");
    // Docker's token dance: the challenge names the realm.
    let a = r.http.get(format!("{}/v2/", r.api)).send().await.unwrap();
    assert_eq!(a.status(), 401);
    let challenge = a.headers()["www-authenticate"].to_str().unwrap().to_string();
    assert!(challenge.starts_with(&format!("Bearer realm=\"http://{}/v2/token\"", r.registry)), "{challenge}");
    let bearer = r.token(Some(&tok), "repository:acme/web:pull,push").await;
    let (config, layer) = (br#"{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}"#.to_vec(), b"a layer".to_vec());
    for blob in [&config, &layer] {
        let a = r.http.post(format!("{}/v2/acme/web/blobs/uploads/?digest={}", r.api, digest(blob))).bearer_auth(&bearer).body(blob.clone()).send().await.unwrap();
        assert_eq!(a.status(), 201, "{}", a.text().await.unwrap());
    }
    let m = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": digest(&config), "size": config.len() },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": digest(&layer), "size": layer.len() }],
    }))
    .unwrap();
    let a = r.http.put(format!("{}/v2/acme/web/manifests/v1", r.api)).bearer_auth(&bearer).header("content-type", "application/vnd.oci.image.manifest.v1+json").body(m.clone()).send().await.unwrap();
    assert_eq!(a.status(), 201, "{}", a.text().await.unwrap());
    let got = r.http.get(format!("{}/v2/acme/web/manifests/v1", r.api)).bearer_auth(&bearer).header("accept", "application/vnd.oci.image.manifest.v1+json").send().await.unwrap();
    assert_eq!(got.status(), 200);
    assert_eq!(got.bytes().await.unwrap().to_vec(), m, "the manifest's bytes as pushed");
    // Private: nobody's token pulls nothing.
    let anon = r.token(None, "repository:acme/web:pull").await;
    assert_eq!(r.http.get(format!("{}/v2/acme/web/manifests/v1", r.api)).bearer_auth(&anon).send().await.unwrap().status(), 401);
    assert_eq!(r.call(reqwest::Method::GET, "/v1/packages/owners/acme/packages/web", None, None).await.0, 404);
    // Public: anyone pulls it, the layer too.
    let (st, p) = r.call(reqwest::Method::PATCH, "/v1/packages/owners/acme/packages/web", Some(&tok), Some(json!({ "visibility": "public" }))).await;
    assert_eq!((st, p["visibility"].as_str()), (200, Some("public")), "{p}");
    let anon = r.token(None, "repository:acme/web:pull").await;
    let a = r.http.get(format!("{}/v2/acme/web/blobs/{}", r.api, digest(&layer))).bearer_auth(&anon).send().await.unwrap();
    assert_eq!(a.status(), 200);
    assert_eq!(a.bytes().await.unwrap().to_vec(), layer);
    let list = r.call(reqwest::Method::GET, "/v1/packages/owners/acme/packages", None, None).await.1;
    assert_eq!(list[0]["image"], json!(format!("{}/acme/web", r.registry)), "{list}");
    // A bot's token logs in as it always did while full access is off (every deployment's for
    // now; with it on, a registry login can't carry its rights nor hold a turn's until it's
    // lowered, and it doesn't log in).
    let (st, b) = r.call(reqwest::Method::POST, "/v1/code/agents/acme/bots", Some(ADMIN), Some(json!({ "handle": "rev", "provider": "claude", "home": { "kind": "sandbox" } }))).await;
    assert!(st == 200 || st == 201, "{b}");
    let (st, t) = r.call(reqwest::Method::POST, "/v1/code/owners/acme/tokens", Some(ADMIN), Some(json!({ "name": "agent:rev" }))).await;
    assert!(st == 200 || st == 201, "{t}");
    let bot = t["token"].as_str().unwrap();
    let a = r.http.get(format!("{}/v2/token?scope=repository:acme/web:pull", r.api)).basic_auth("ci", Some(format!(" {bot} "))).send().await.unwrap();
    assert_eq!(a.status(), 200);
    // A wrong password is refused at the token endpoint, not let through as nobody.
    let a = r.http.get(format!("{}/v2/token?scope=repository:acme/web:push", r.api)).basic_auth("ci", Some("rlc_not-a-token")).send().await.unwrap();
    assert_eq!(a.status(), 401);
}

fn docker(args: &[&str]) -> (bool, String) {
    let o = Command::new("docker").args(args).output().expect("docker runs");
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

/// `docker run --rm` of `image` with `dir` as `/work` (the working directory).
fn run_in(image: &str, dir: &Path, entrypoint: Option<&str>, args: &[&str]) -> String {
    let vol = format!("{}:/work", dir.display());
    let mut a: Vec<&str> = vec!["run", "--rm", "-v", &vol, "-w", "/work"];
    a.extend_from_slice(docker_net());
    if let Some(e) = entrypoint {
        a.extend_from_slice(&["--entrypoint", e]);
    }
    a.push(image);
    a.extend_from_slice(args);
    let (ok, out) = docker(&a);
    assert!(ok, "docker {a:?}:\n{out}");
    out
}

fn workdir() -> (tempfile::TempDir, PathBuf) {
    // Under the home directory: Docker Desktop shares it with its VM (a macOS /var/folders path
    // isn't always).
    let base = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(".cache/roll-packages-test");
    std::fs::create_dir_all(&base).unwrap();
    let d = tempfile::tempdir_in(base).unwrap();
    let p = d.path().to_path_buf();
    (d, p)
}

/// Real registry clients: oras pushes an artifact, pulls it back byte for byte, attaches an SBOM
/// and finds it as a referrer; helm pushes a chart and pulls it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_clients_push_and_pull() {
    if std::env::var("ROLL_PACKAGES_DOCKER").as_deref() != Ok("1") {
        eprintln!("skipped: ROLL_PACKAGES_DOCKER=1 runs oras and helm in Docker (pnpm test:packages --docker)");
        return;
    }
    let r = start().await;
    let tok = r.owner("acme").await;
    let (_keep, dir) = workdir();
    std::fs::write(dir.join("notes.txt"), "keep the code rolling\n").unwrap();
    std::fs::write(dir.join("sbom.json"), r#"{"spdxVersion":"SPDX-2.3"}"#).unwrap();
    let reference = format!("{}/acme/notes:v1", r.registry);
    let login = ["--plain-http", "-u", "ci", "-p", tok.as_str()];
    let mut push = vec!["push"];
    push.extend_from_slice(&login);
    push.extend_from_slice(&[&reference, "--artifact-type", "application/vnd.roll.notes", "notes.txt:text/plain"]);
    run_in(ORAS_IMAGE, &dir, None, &push);
    let mut pull = vec!["pull"];
    pull.extend_from_slice(&login);
    pull.extend_from_slice(&[&reference, "-o", "out"]);
    run_in(ORAS_IMAGE, &dir, None, &pull);
    assert_eq!(std::fs::read_to_string(dir.join("out/notes.txt")).unwrap(), "keep the code rolling\n");
    let mut attach = vec!["attach"];
    attach.extend_from_slice(&login);
    attach.extend_from_slice(&[&reference, "--artifact-type", "application/spdx+json", "sbom.json:application/spdx+json"]);
    run_in(ORAS_IMAGE, &dir, None, &attach);
    let mut discover = vec!["discover"];
    discover.extend_from_slice(&login);
    discover.extend_from_slice(&["--format", "json", &reference]);
    let found = run_in(ORAS_IMAGE, &dir, None, &discover);
    assert!(found.contains("application/spdx+json"), "{found}");
    // helm: a chart made, pushed and pulled back.
    std::fs::create_dir_all(dir.join("demo/templates")).unwrap();
    std::fs::write(dir.join("demo/Chart.yaml"), "apiVersion: v2\nname: demo\nversion: 0.3.0\n").unwrap();
    let script = format!(
        "set -e; helm package demo -d /work >/dev/null; helm registry login {reg} --plain-http -u ci -p {tok} >/dev/null; helm push demo-0.3.0.tgz oci://{reg}/acme/charts --plain-http; mkdir -p pulled; helm pull oci://{reg}/acme/charts/demo --version 0.3.0 --plain-http -d pulled",
        reg = r.registry
    );
    run_in(HELM_IMAGE, &dir, Some("sh"), &["-c", &script]);
    assert!(dir.join("pulled/demo-0.3.0.tgz").is_file());
    let list = r.call(reqwest::Method::GET, "/v1/packages/owners/acme/packages?sort=name", Some(&tok), None).await.1;
    let kinds: Vec<(String, String)> = list.as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap().into(), p["kind"].as_str().unwrap().into())).collect();
    assert_eq!(kinds, [("charts/demo".to_string(), "helm".to_string()), ("notes".to_string(), "artifact".to_string())], "{list}");
}

/// The OCI distribution-spec conformance suite against rolld: every test's outcome compared with
/// `tests/oci-conformance/expected.txt` (the ones known not to pass, and why). A regression fails,
/// and so does an unexpected pass (take its line out).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oci_conformance() {
    if std::env::var("ROLL_OCI_CONFORMANCE").as_deref() != Ok("1") {
        eprintln!("skipped: ROLL_OCI_CONFORMANCE=1 runs the conformance suite in Docker (pnpm test:oci-conformance)");
        return;
    }
    // The suite asks for a token before nearly every request (registry clients keep theirs).
    let r = start_with(&[("ROLL_PACKAGES_MINT_RATE", "100000")]).await;
    let tok = r.owner("conformance").await;
    let (_keep, dir) = workdir();
    let vol = format!("{}:/report", dir.display());
    let root = format!("OCI_ROOT_URL=http://{}", r.registry);
    let pass = format!("OCI_PASSWORD={tok}");
    let mut a: Vec<&str> = vec!["run", "--rm", "--platform", "linux/amd64", "-v", &vol];
    a.extend_from_slice(docker_net());
    for e in [
        root.as_str(),
        "OCI_NAMESPACE=conformance/repo",
        "OCI_CROSSMOUNT_NAMESPACE=conformance/other",
        "OCI_USERNAME=ci",
        pass.as_str(),
        "OCI_TEST_PULL=1",
        "OCI_TEST_PUSH=1",
        "OCI_TEST_CONTENT_DISCOVERY=1",
        "OCI_TEST_CONTENT_MANAGEMENT=1",
        "OCI_HIDE_SKIPPED_WORKFLOWS=0",
        "OCI_REPORT_DIR=/report",
    ] {
        a.extend_from_slice(&["-e", e]);
    }
    // `OCI_DEBUG=1` prints every request and answer.
    let debug = format!("OCI_DEBUG={}", std::env::var("OCI_DEBUG").unwrap_or_default());
    a.extend_from_slice(&["-e", &debug]);
    a.push(CONFORMANCE_IMAGE);
    let (_, out) = docker(&a);
    let junit = std::fs::read_to_string(dir.join("junit.xml")).unwrap_or_else(|_| panic!("no junit.xml: the suite didn't run:\n{out}"));
    let failed = failures(&junit);
    let expected_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/oci-conformance/expected.txt");
    let expected: std::collections::BTreeSet<String> = std::fs::read_to_string(&expected_path)
        .unwrap()
        .lines()
        .map(|l| l.split(" # ").next().unwrap_or("").trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    let regressions: Vec<(&String, &String)> = failed.iter().filter(|(n, _)| !expected.contains(*n)).collect();
    let fixed: Vec<&String> = expected.iter().filter(|n| !failed.contains_key(*n)).collect();
    let total = junit.matches("<testcase").count();
    eprintln!("oci-conformance: {total} tests, {} failed, {} expected to fail", failed.len(), expected.len());
    assert!(regressions.is_empty() && fixed.is_empty(), "failing and not in expected.txt: {regressions:#?}\npassing but in expected.txt (take them out): {fixed:#?}\n{out}");
}

/// The failed test cases in a junit report: name → the start of its failure's message.
fn failures(junit: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for case in junit.split("<testcase").skip(1) {
        let body = case.split("</testcase>").next().unwrap_or(case);
        let Some(at) = body.find("<failure").or_else(|| body.find("<error")) else { continue };
        if let Some(name) = case.split("name=\"").nth(1).and_then(|n| n.split('"').next()) {
            let why: String = unescape(&body[at..]).chars().take(400).collect();
            out.insert(unescape(name), why);
        }
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&#34;", "\"").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}
