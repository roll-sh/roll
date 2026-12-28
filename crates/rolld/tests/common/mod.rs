//! Starting rolld in a test: every listener on `127.0.0.1:0`, so the OS picks each port as rolld
//! binds it, and the addresses read back from `--addr-file` (`src/listen.rs`). A port the test
//! picked and let go before rolld bound it could be taken by another test binary in between.
#![allow(dead_code)] // each test binary uses its own part of it

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// rolld's own listeners (the edge's are [`EDGE`]).
pub const LISTENERS: &[&str] = &[
    "api",
    "proxy",
    "redis",
    "redis-http",
    "sqlite",
    "mysql",
    "kafka",
    "s3",
    "storage-api",
    "queues-amqp",
    "queues-management",
    "queues-stomp",
    "queues-web-stomp",
    "queues-mqtt",
    "queues-web-mqtt",
    "queues-stream",
    "queues-http",
    "nosql-cql",
    "nosql-cql-shard-aware",
    "nosql-alternator",
    "nosql-rest",
    "search-http",
    "apps-listen",
    "previews-smtp",
];

/// The edge's public listeners (`ROLL_EDGE=1`).
pub const EDGE: &[&str] = &["edge-https", "edge-pg", "edge-redis", "edge-mysql", "edge-kafka", "edge-nosql", "edge-amqps", "edge-mqtts", "edge-stomps", "edge-mq-stream"];

/// How long rolld may take to bind its listeners (a loaded machine, a cold Docker).
const STARTUP: Duration = Duration::from_secs(120);

/// Each of `listeners` (flag names, without `--`) on `127.0.0.1:0`, rolld's stderr to a file, and
/// `--addr-file`, both in `dir`. A file left by an earlier start in `dir` is removed first.
pub fn on_any_port(cmd: &mut Command, listeners: &[&str], dir: &Path) -> Started {
    for name in listeners {
        cmd.arg(format!("--{name}")).arg("127.0.0.1:0");
    }
    // No metadata probe container a start (apps' own Docker tests cover it).
    cmd.env("ROLL_APPS_METADATA_CHECK", "0");
    // A test often kills rolld before the three throwaway computes finish.
    // pg-control's decoy suite exercises eager learning.
    cmd.env("ROLL_PG_LEARN_AT_START", "0");
    // The subnets roll apps' networks take, as the caller's environment set them: tests clear
    // rolld's environment, and the default (10.252.0.0/16) collides with a dev rolld's networks.
    if let Ok(nets) = std::env::var("ROLL_APPS_NETWORKS") {
        cmd.env("ROLL_APPS_NETWORKS", nets);
    }
    let addr_file = dir.join("rolld-addrs.json");
    let _ = std::fs::remove_file(&addr_file);
    let stderr = dir.join("rolld.stderr");
    cmd.arg("--addr-file").arg(&addr_file).stderr(std::fs::File::create(&stderr).expect("rolld's stderr file"));
    Started { addr_file, stderr }
}

/// Where a rolld being started writes its addresses and its stderr (unless the test pipes it).
pub struct Started {
    pub addr_file: PathBuf,
    pub stderr: PathBuf,
}

impl Started {
    /// Wait until rolld has written its addresses, failing with its stderr's tail if it exits
    /// first or takes longer than [`STARTUP`].
    pub async fn addrs(&self, child: &mut Child) -> Addrs {
        self.addrs_or(child, || self.tail()).await
    }

    /// [`Started::addrs`], failing with `output` (rolld's output, where the test reads it).
    pub async fn addrs_or(&self, child: &mut Child, output: impl Fn() -> String) -> Addrs {
        let started = Instant::now();
        loop {
            if let Ok(bytes) = std::fs::read(&self.addr_file) {
                return Addrs(serde_json::from_slice(&bytes).expect("rolld's addr file is JSON"));
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("rolld exited ({status}) before it listened:\n{}", output());
            }
            assert!(started.elapsed() < STARTUP, "rolld didn't listen within {STARTUP:?}:\n{}", output());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The last lines rolld wrote to stderr.
    pub fn tail(&self) -> String {
        let text = std::fs::read_to_string(&self.stderr).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(60)..].join("\n")
    }
}

/// A rolld's listeners, by flag name: `{"api": "127.0.0.1:41234", …}`, and `"sealed": true`
/// while a sealed start waits for its shares.
pub struct Addrs(HashMap<String, serde_json::Value>);

impl Addrs {
    /// `name`'s address (`127.0.0.1:41234`); panics when rolld doesn't listen on it.
    pub fn addr(&self, name: &str) -> String {
        self.get(name).unwrap_or_else(|| panic!("rolld doesn't listen on {name}: {:?}", self.0))
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).and_then(|v| v.as_str()).map(String::from)
    }

    pub fn port(&self, name: &str) -> u16 {
        self.addr(name).rsplit_once(':').and_then(|(_, p)| p.parse().ok()).expect("a port")
    }

    /// `http://<name's address>`.
    pub fn url(&self, name: &str) -> String {
        format!("http://{}", self.addr(name))
    }

    pub fn sealed(&self) -> bool {
        self.0.get("sealed").and_then(|v| v.as_bool()).unwrap_or(false)
    }
}

/// Invite somebody with the operator's token and `body` (`{email, admin?, handle?}`), and sign them in by email code (from the
/// outbox): the session cookie, as `name=value`.
pub async fn sign_in(http: &reqwest::Client, api: &str, operator: &str, outbox: &Path, body: serde_json::Value) -> String {
    let email = body["email"].as_str().unwrap().to_string();
    let email = email.as_str();
    let invite: serde_json::Value = http
        .post(format!("{api}/v1/accounts/invites"))
        .bearer_auth(operator)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let start: serde_json::Value = http
        .post(format!("{api}/v1/accounts/email/start"))
        .json(&serde_json::json!({ "email": email, "invite": invite["token"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut code = None;
    for _ in 0..200 {
        let mails = std::fs::read_dir(outbox).into_iter().flatten().flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.'));
        code = mails
            .filter_map(|e| serde_json::from_slice::<serde_json::Value>(&std::fs::read(e.path()).ok()?).ok())
            .filter(|m| m["to"].as_str() == Some(email))
            .find_map(|m| m["subject"].as_str().filter(|s| s.contains("sign-in code")).map(|s| s[..6].to_string()));
        if code.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let verify = http
        .post(format!("{api}/v1/accounts/email/verify"))
        .json(&serde_json::json!({ "challenge": start["challenge"], "code": code.expect("a sign-in mail") }))
        .send()
        .await
        .unwrap();
    assert_eq!(verify.status(), 200);
    let set = verify.headers()["set-cookie"].to_str().unwrap();
    set.split(';').next().unwrap().to_string()
}

/// Takes away what roll apps made in Docker for the rolld of `home`, when dropped: a rolld killed in
/// the middle of a build leaves its builder and its networks, and those hold the range of addresses
/// the next rolld wants. Make it before the rolld, so that it's dropped after it. Without Docker it
/// does nothing.
pub struct AppsLeftovers {
    label: String,
}

impl AppsLeftovers {
    pub fn of(home: &Path) -> AppsLeftovers {
        AppsLeftovers { label: format!("label=sh.roll.apps.home={}", home.join("apps").display()) }
    }

    /// What `docker <list>` names of this home's, removed with `docker <remove>`; the names.
    fn remove(&self, list: &[&str], filter: &str, remove: &[&str]) -> Vec<String> {
        let Ok(out) = Command::new("docker").args(list).args(["--filter", filter]).output() else { return Vec::new() };
        let names: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
        if !names.is_empty() {
            let _ = Command::new("docker").args(remove).args(&names).output();
        }
        names
    }
}

impl Drop for AppsLeftovers {
    fn drop(&mut self) {
        // buildx labels nothing it makes: its container is found by its builder's name, which is
        // the network's. And a `docker` the killed rolld had started can still make something, so
        // it's over only when twice in a row nothing was there.
        let mut builders = std::collections::BTreeSet::new();
        let (end, mut clean) = (Instant::now() + Duration::from_secs(30), 0);
        while clean < 2 && Instant::now() < end {
            let mut found = self.remove(&["ps", "-aq"], &self.label, &["rm", "-fv"]);
            if let Ok(out) = Command::new("docker").args(["network", "ls", "--format", "{{.Name}}", "--filter", &self.label]).output() {
                builders.extend(String::from_utf8_lossy(&out.stdout).split_whitespace().filter(|n| n.contains("buildkit-")).map(String::from));
            }
            for b in &builders {
                let container = format!("buildx_buildkit_{b}0");
                let there = self.remove(&["ps", "-a", "--format", "{{.Names}}"], &format!("name=^{container}$"), &["rm", "-fv"]);
                if !there.is_empty() {
                    let _ = Command::new("docker").args(["buildx", "rm", "-f", b]).output();
                }
                found.extend(there);
                found.extend(self.remove(&["volume", "ls", "-q"], &format!("name=^{container}_state$"), &["volume", "rm"]));
            }
            found.extend(self.remove(&["network", "ls", "-q"], &self.label, &["network", "rm"]));
            found.extend(self.remove(&["volume", "ls", "-q"], &self.label, &["volume", "rm"]));
            found.extend(self.remove(&["images", "-q"], &self.label, &["rmi", "-f"]));
            clean = if found.is_empty() { clean + 1 } else { 0 };
            if clean < 2 {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}
