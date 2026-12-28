//! `roll agent …`, the real binary against a real relay (code-control's router on a free port):
//! the device login and the file it writes, a login with a machine token, `up` connecting a
//! daemon that answers commands, Ctrl-C stopping it cleanly, `status`, `logout`, and a revoked
//! machine stopping `up`.

use code_control::{Code, Config};
use pg_storage::{Objects, StorageConfig};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Env {
    api: String,
    http: reqwest::Client,
    /// `ROLL_AGENT_CONFIG`.
    login: PathBuf,
    /// `ROLL_AGENT_HOME`: the daemon's data.
    data: PathBuf,
    dir: tempfile::TempDir,
    _code: Arc<Code>,
}

async fn env() -> Env {
    env_with(|_| {}).await
}

/// [`env`] with the relay's config adjusted, and `setup` run on it before it serves.
async fn env_with(f: impl FnOnce(&mut Config)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let mut config = Config::local(dir.path().join("home"));
    config.api_url = api.clone();
    config.git_url = format!("{api}/git");
    f(&mut config);
    let code = Code::open(config, objects).unwrap();
    let router = code_control::api::router(code.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let data = dir.path().join("agent");
    std::fs::create_dir_all(&data).unwrap();
    // No real provider runs in tests: point them at binaries that don't exist.
    // Clones of roll code repos stay in the test's directory, never `~/roll`.
    let config = format!(
        "[providers.codex]\nbinary = \"/nonexistent/codex\"\n\n[providers.claude]\nbinary = \"/nonexistent/claude\"\n\n[code]\nclone_dir = {:?}\n",
        dir.path().join("clones").to_str().unwrap()
    );
    std::fs::write(data.join("config.toml"), config).unwrap();
    let env = Env { api, http: reqwest::Client::new(), login: dir.path().join("config/roll/agent.json"), data, dir, _code: code };
    let (s, _) = env.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    assert!(s.is_success());
    env
}

impl Env {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(args)
            .current_dir(self.dir.path())
            .env("ROLL_API_URL", &self.api)
            .env("ROLL_AGENT_CONFIG", &self.login)
            .env("ROLL_AGENT_HOME", &self.data)
            .env("NO_COLOR", "1")
            .env_remove("ROLL_AGENT_TOKEN")
            .env_remove("ROLL_AGENT_FAKE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut c = self.cmd(args);
        tokio::task::spawn_blocking(move || c.output().unwrap()).await.unwrap()
    }

    /// `roll --json …`'s answer.
    async fn json_of(&self, args: &[&str]) -> Value {
        let out = self.run(&[&["--json"], args].concat()).await;
        assert!(out.status.success(), "roll {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("roll {args:?}: not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)))
    }

    async fn req(&self, method: &str, path: &str, body: Option<Value>) -> (reqwest::StatusCode, Value) {
        let mut b = self.http.request(method.parse().unwrap(), format!("{}{path}", self.api));
        if let Some(v) = body {
            b = b.json(&v);
        }
        let r = b.send().await.unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
    }

    async fn machines(&self) -> Vec<Value> {
        self.req("GET", "/v1/code/agents/acme/machines", None).await.1.as_array().cloned().unwrap_or_default()
    }

    /// `roll agent login --name <name>`, approved from the API as soon as it prints its code;
    /// what it printed after.
    async fn login(&self, name: &str) -> String {
        let mut child = self.cmd(&["agent", "login", "--name", name]).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let mut printed = Vec::new();
        let code = loop {
            let line = rx.recv_timeout(Duration::from_secs(10)).expect("login prints a code");
            printed.push(line.clone());
            if let Some(c) = line.split("confirm the code ").nth(1) {
                break c.trim().to_string();
            }
        };
        assert!(printed.iter().any(|l| l.contains("/dashboard/agents/connect?code=")), "{printed:?}");
        // It said which machine it is, for the dashboard to show before approving.
        let (s, p) = self.req("GET", &format!("/v1/code/agents/acme/login/{code}"), None).await;
        assert_eq!(s, 200, "{p}");
        assert_eq!((p["name"].as_str(), p["os"].as_str()), (Some(name), Some(std::env::consts::OS)), "{p}");
        assert!(p["hostname"].as_str().is_some_and(|h| !h.is_empty()), "{p}");
        let (s, v) = self.req("POST", "/v1/code/agents/acme/login/approve", Some(json!({ "user_code": code }))).await;
        assert_eq!(s, 204, "{v}");
        let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap()).await.unwrap();
        assert!(out.status.success(), "login failed: {}", String::from_utf8_lossy(&out.stderr));
        tokio::time::sleep(Duration::from_millis(50)).await;
        rx.try_iter().collect::<Vec<_>>().join("\n")
    }
}

fn wait_for(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(s) = child.try_wait().unwrap() {
            return Some(s);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The environment process `pid` was started with (Linux's `/proc/<pid>/environ`) holds none of
/// the sandbox variables and not `secret`, and neither does its command line, which any process
/// on the machine can read (a sandbox's `/proc` isn't `hidepid`; docs/code/bots.md §7.3).
/// Elsewhere there's no `/proc` to read: nothing to check.
fn assert_environ_clean(pid: u32, secret: &str) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let cmdline = String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/cmdline")).unwrap()).replace('\0', " ");
    assert!(cmdline.contains("agent") && !cmdline.contains(secret) && !cmdline.contains("rlm_"), "the daemon's command line: {cmdline}");
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    let vars: Vec<String> = environ.split(|b| *b == 0).map(|v| String::from_utf8_lossy(v).into_owned()).collect();
    assert!(vars.iter().any(|v| v.starts_with("ROLL_AGENT_CONFIG=")), "that's the daemon's environment: {vars:?}");
    for v in &vars {
        assert!(!v.contains(secret), "{v}");
        assert!(!["ROLL_AGENT_TOKEN=", "ROLL_AGENT_NAME="].iter().any(|k| v.starts_with(k)), "{v}");
    }
}

/// Stderr lines of a running child, as they come.
fn lines(child: &mut Child) -> std::sync::mpsc::Receiver<String> {
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    rx
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_up_status_and_logout() {
    let e = env().await;
    // Not logged in yet.
    let out = e.run(&["agent", "status"]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("roll agent login"));

    let said = e.login("laptop").await;
    assert!(said.contains("Connected laptop to acme"), "{said}");
    let mode = std::fs::metadata(&e.login).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    assert_eq!((saved["owner"].as_str(), saved["name"].as_str(), saved["api"].as_str()), (Some("acme"), Some("laptop"), Some(e.api.as_str())));
    assert!(saved["token"].as_str().unwrap().starts_with("rlm_"));
    let machine = saved["machine"].as_str().unwrap().to_string();
    assert_eq!(e.machines().await[0]["id"], machine.as_str());

    let out = e.run(&["--json", "agent", "status"]).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((v["accepted"].as_bool(), v["machine"].as_str()), (Some(true), Some(machine.as_str())));

    // `up`: online, and commands reach the daemon.
    let mut up = e.cmd(&["agent", "up"]).spawn().unwrap();
    let log = lines(&mut up);
    let deadline = Instant::now() + Duration::from_secs(20);
    // Online, and its hello (the providers) stored: the link can come up a beat before it.
    loop {
        let m = &e.machines().await[0];
        if m["online"].as_bool().unwrap_or(false) && m["info"]["providers"].is_array() {
            break;
        }
        assert!(Instant::now() < deadline, "never online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info = &e.machines().await[0]["info"];
    for id in ["codex", "claude"] {
        let p = info["providers"].as_array().unwrap().iter().find(|p| p["id"] == id).cloned().unwrap_or_else(|| panic!("{id}: {info}"));
        assert_eq!(p["installed"], false, "{info}");
    }
    let project = e.dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let cmd = json!({ "id": "c1", "command": { "type": "project.add", "path": project, "name": "proj" } });
    let (s, reply) = e.req("POST", &format!("/v1/code/agents/acme/machines/{machine}/commands"), Some(cmd)).await;
    assert_eq!((s.as_u16(), reply["type"].as_str()), (200, Some("created")), "{reply}");
    let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
    assert!(state["entities"].as_array().unwrap().iter().any(|m| m["entity"]["kind"] == "project" && m["entity"]["name"] == "proj"), "{state}");

    // Ctrl-C: a clean stop, and the machine goes offline.
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(up.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut up, Duration::from_secs(10))).await.unwrap().expect("stopped on Ctrl-C");
    assert!(status.success(), "{status:?}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let said: Vec<String> = log.try_iter().collect();
    assert!(said.iter().any(|l| l.contains("connected to roll as acme/")), "{said:?}");
    assert!(said.iter().any(|l| l.contains("stopped")), "{said:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.machines().await[0]["online"].as_bool().unwrap_or(true) {
        assert!(Instant::now() < deadline, "never offline");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Logout: the machine is gone from roll and the file from here.
    let out = e.run(&["agent", "logout"]).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!e.login.exists());
    assert!(e.machines().await.is_empty());
    assert!(!e.run(&["agent", "status"]).await.status.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_machine_stops_up_with_a_clear_error() {
    let e = env().await;
    e.login("box").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let mut up = e.cmd(&["agent", "up"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !e.machines().await.first().is_some_and(|m| m["online"] == true) {
        assert!(Instant::now() < deadline, "never online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (s, _) = e.req("DELETE", &format!("/v1/code/agents/acme/machines/{machine}"), None).await;
    assert_eq!(s, 204);
    let out = tokio::task::spawn_blocking(move || {
        wait_for(&mut up, Duration::from_secs(10)).expect("up stops");
        up.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("roll agent login"), "{}", String::from_utf8_lossy(&out.stderr));
    // `status` says so too.
    let out = e.run(&["agent", "status"]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("revoked"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_denied_login_fails() {
    let e = env().await;
    let mut child = e.cmd(&["--json", "agent", "login"]).spawn().unwrap();
    let mut first = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut first).unwrap();
    let start: Value = serde_json::from_str(&first).unwrap();
    let (s, _) = e.req("POST", "/v1/code/agents/acme/login/deny", Some(json!({ "user_code": start["user_code"] }))).await;
    assert_eq!(s, 204);
    let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap()).await.unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("denied"));
    assert!(!e.login.exists());
}

/// A sandbox has no login file: `up` takes the machine token roll gave it from the environment
/// (`ROLL_AGENT_TOKEN` with `ROLL_API_URL`), and what it starts doesn't inherit the token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn up_takes_a_sandbox_token_from_the_environment() {
    use base64::Engine;
    let e = env().await;
    let (s, minted) = e.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "sandbox" }))).await;
    assert_eq!(s, 201, "{minted}");
    let (machine, token) = (minted["machine"]["id"].as_str().unwrap().to_string(), minted["token"].as_str().unwrap().to_string());
    assert!(!e.login.exists());
    let mut up = e
        .cmd(&["agent", "up"])
        .env("IS_SANDBOX", "1")
        .env("ROLL_AGENT_TOKEN", &token)
        .env("ROLL_AGENT_MACHINE", &machine)
        .env("ROLL_AGENT_OWNER", "acme")
        .env("ROLL_AGENT_NAME", "sandbox")
        .spawn()
        .unwrap();
    let log = lines(&mut up);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !e.machines().await[0]["online"].as_bool().unwrap_or(false) {
        assert!(Instant::now() < deadline, "never online: {:?}", log.try_iter().collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!e.login.exists(), "the token isn't written anywhere");
    // Not in the daemon's own environment either (`/proc/<pid>/environ` keeps what a process
    // started with, and the user's other processes can read it).
    assert_environ_clean(up.id(), &token);

    // A checkpoint can restore the old socket with no more frames coming. Pause
    // this daemon between relay pings and require a new hello before the next ping.
    let connected = || {
        while let Ok(line) = log.recv_timeout(Duration::from_secs(8)) {
            if line.contains("connected to roll as") {
                return;
            }
        }
        panic!("no welcome from the relay");
    };
    connected();
    // SAFETY: stop and resume only the child this test started.
    unsafe { libc::kill(up.id() as i32, libc::SIGSTOP) };
    std::thread::sleep(Duration::from_millis(3300));
    // SAFETY: the same child as above.
    unsafe { libc::kill(up.id() as i32, libc::SIGCONT) };
    connected();

    // A terminal on the machine doesn't see the token.
    let open = json!({ "id": "t1", "command": { "type": "terminal.open", "command": "echo \"token=[$ROLL_AGENT_TOKEN] machine=[$ROLL_AGENT_MACHINE]\"; sleep 5", "cols": 80, "rows": 24 } });
    let (s, reply) = e.req("POST", &format!("/v1/code/agents/acme/machines/{machine}/commands"), Some(open)).await;
    assert_eq!((s.as_u16(), reply["type"].as_str()), (200, Some("created")), "{reply}");
    let terminal = reply["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    let seen = loop {
        let cmd = json!({ "id": format!("s{}", Instant::now().elapsed().as_nanos()), "command": { "type": "terminal.scrollback", "terminal": terminal } });
        let (_, r) = e.req("POST", &format!("/v1/code/agents/acme/machines/{machine}/commands"), Some(cmd)).await;
        let text = String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(r["data"].as_str().unwrap_or("")).unwrap_or_default()).into_owned();
        if text.contains("token=[") {
            break text;
        }
        assert!(Instant::now() < deadline, "the terminal said nothing: {r}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(seen.contains("token=[] machine=[]"), "{seen}");
    assert!(!seen.contains(&token));

    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(up.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut up, Duration::from_secs(10))).await.unwrap().expect("stopped on Ctrl-C");
    assert!(status.success(), "{status:?}");

    // With a login file the file wins, and the variables are dropped all the same.
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.machines().await[0]["online"].as_bool().unwrap_or(false) {
        assert!(Instant::now() < deadline, "still online after Ctrl-C");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let out = e.run(&["agent", "login", "--machine-token", &token]).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let mut up = e.cmd(&["agent", "up"]).env("ROLL_AGENT_TOKEN", "rlm_from_the_environment").env("ROLL_AGENT_NAME", "sandbox").spawn().unwrap();
    let log = lines(&mut up);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !e.machines().await[0]["online"].as_bool().unwrap_or(false) {
        assert!(Instant::now() < deadline, "never online: {:?}", log.try_iter().collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_environ_clean(up.id(), "rlm_from_the_environment");
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(up.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut up, Duration::from_secs(10))).await.unwrap().expect("stopped on Ctrl-C");
    assert!(status.success(), "{status:?}");
    std::fs::remove_file(&e.login).unwrap();

    // A token that isn't a machine token is refused up front.
    let out = {
        let mut c = e.cmd(&["agent", "up"]);
        c.env("ROLL_AGENT_TOKEN", "rlc_nope");
        tokio::task::spawn_blocking(move || c.output().unwrap()).await.unwrap()
    };
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("ROLL_AGENT_TOKEN"), "{}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_token_logs_in_without_a_code() {
    let e = env().await;
    let (s, minted) = e.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "build-box" }))).await;
    assert_eq!(s, 201, "{minted}");
    let token = minted["token"].as_str().unwrap().to_string();
    let machine = minted["machine"]["id"].as_str().unwrap().to_string();

    let out = e.run(&["--json", "agent", "login", "--machine-token", &token]).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((said["status"].as_str(), said["machine"].as_str(), said["owner"].as_str(), said["name"].as_str()), (Some("approved"), Some(machine.as_str()), Some("acme"), Some("build-box")));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    assert_eq!(saved, json!({ "api": e.api, "machine": machine, "owner": "acme", "name": "build-box", "token": token }));
    assert_eq!(std::fs::metadata(&e.login).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(e.run(&["agent", "status"]).await.status.success());
    std::fs::remove_file(&e.login).unwrap();

    // From the environment too (sandboxes and scripts), and the text output.
    let mut c = e.cmd(&["agent", "login"]);
    c.env("ROLL_AGENT_TOKEN", &token);
    let out = tokio::task::spawn_blocking(move || c.output().unwrap()).await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Connected build-box to acme"), "{}", String::from_utf8_lossy(&out.stdout));

    // Not a machine token, a revoked one, or with --name: exit 1/2, nothing new written.
    std::fs::remove_file(&e.login).unwrap();
    let out = e.run(&["agent", "login", "--machine-token", "rlc_nope"]).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("rlm_"), "{}", String::from_utf8_lossy(&out.stderr));
    let (s, _) = e.req("DELETE", &format!("/v1/code/agents/acme/machines/{machine}"), None).await;
    assert_eq!(s, 204);
    let out = e.run(&["agent", "login", "--machine-token", &token]).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("doesn't accept"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!e.run(&["agent", "login", "--machine-token", &token, "--name", "x"]).await.status.success());
    assert!(!e.login.exists());
}

/// "Connect your computer": the dashboard's install code, given as install.sh gives it
/// (`ROLL_AGENT_CODE`), becomes this machine's login once; `service install` writes a user unit that
/// runs this binary's `agent up` with no credential in it (launchd or systemd are fakes on `PATH`
/// that only log what they're asked), again the same; `logout` takes the service with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_install_code_logs_in_once_and_the_service_runs_up_without_a_secret() {
    let e = env().await;
    let mint = || async { e.req("POST", "/v1/code/agents/acme/install-codes", None).await };
    let (s, made) = mint().await;
    assert_eq!(s, 201, "{made}");
    let (code, machine) = (made["code"].as_str().unwrap().to_string(), made["machine"].as_str().unwrap().to_string());

    // A home of its own, and the service managers as fakes.
    let home = e.dir.path().join("home-svc");
    let bin = e.dir.path().join("fakebin");
    let calls = e.dir.path().join("calls.log");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    for tool in ["launchctl", "systemctl", "loginctl"] {
        let script = format!("#!/bin/sh\necho \"{tool} $*\" >> {:?}\n", calls.to_str().unwrap());
        std::fs::write(bin.join(tool), script).unwrap();
        std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let run = |args: &[&str], code: Option<&str>| {
        let mut c = e.cmd(args);
        c.env("HOME", &home).env("PATH", &path).env_remove("XDG_CONFIG_HOME").env_remove("ROLL_AGENT_CODE");
        if let Some(code) = code {
            c.env("ROLL_AGENT_CODE", code);
        }
        async move { tokio::task::spawn_blocking(move || c.output().unwrap()).await.unwrap() }
    };

    let out = run(&["agent", "login"], Some(&code)).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("to acme as"), "{}", String::from_utf8_lossy(&out.stdout));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    assert_eq!((saved["machine"].as_str(), saved["owner"].as_str()), (Some(machine.as_str()), Some("acme")));
    let token = saved["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("rlm_"));
    assert_eq!(std::fs::metadata(&e.login).unwrap().permissions().mode() & 0o777, 0o600);
    // Once.
    let out = run(&["agent", "login"], Some(&code)).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("already used or has expired"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&e.login).unwrap()).unwrap(), saved, "nothing new written");

    let unit = if cfg!(target_os = "macos") { home.join("Library/LaunchAgents/sh.roll.agent.plist") } else { home.join(".config/systemd/user/roll-agent.service") };
    let out = run(&["agent", "service", "install"], None).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = std::fs::read_to_string(&unit).unwrap();
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_roll")).unwrap();
    for want in [exe.to_str().unwrap(), "ROLL_AGENT_SERVICE", e.login.to_str().unwrap(), bin.to_str().unwrap()] {
        assert!(text.contains(want), "{want} in {text}");
    }
    for never in [token.as_str(), code.as_str(), "ROLL_AGENT_TOKEN", "ROLL_AGENT_CODE"] {
        assert!(!text.contains(never), "{never} in {text}");
    }
    if cfg!(target_os = "macos") {
        assert!(text.contains("<string>agent</string>\n        <string>up</string>"), "{text}");
        assert!(text.contains("<key>RunAtLoad</key>\n    <true/>") && text.contains("<key>SuccessfulExit</key>\n        <false/>"), "{text}");
        assert!(text.contains(home.join("Library/Logs/roll/agent.log").to_str().unwrap()), "{text}");
    } else {
        assert!(text.contains(&format!("ExecStart=\"{}\" agent up", exe.display())), "{text}");
        assert!(text.contains("Restart=on-failure") && text.contains("WantedBy=default.target"), "{text}");
    }
    let said = std::fs::read_to_string(&calls).unwrap();
    if cfg!(target_os = "macos") {
        assert!(said.contains(&format!("launchctl bootstrap gui/{} {}", unsafe { libc::getuid() }, unit.display())), "{said}");
    } else {
        for want in ["systemctl --user daemon-reload", "systemctl --user enable roll-agent.service", "systemctl --user restart roll-agent.service", "loginctl enable-linger"] {
            assert!(said.contains(want), "{want} in {said}");
        }
    }
    // Again: the same unit, restarted.
    let out = run(&["agent", "service", "install"], None).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), text);
    let out = run(&["--json", "agent", "service", "status"], None).await;
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["installed"], true, "{v}");

    // A second code on this computer replaces its login: the old machine leaves roll.
    let (_, made) = mint().await;
    let out = run(&["agent", "login"], Some(made["code"].as_str().unwrap())).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ids: Vec<Value> = e.machines().await.iter().map(|m| m["id"].clone()).collect();
    assert_eq!(ids, vec![made["machine"].clone()]);

    // Logout: the machine, the login and the service go.
    let out = run(&["agent", "logout"], None).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!unit.exists() && !e.login.exists());
    assert!(e.machines().await.is_empty());
    let said = std::fs::read_to_string(&calls).unwrap();
    assert!(said.contains(if cfg!(target_os = "macos") { "launchctl bootout" } else { "systemctl --user disable --now roll-agent.service" }), "{said}");
}

/// What a sandbox going to sleep does to `roll agent up`: SIGTERM while a run waits on an approval
/// stops it cleanly with the run still waiting on roll (records sent before it exits), and after the
/// next start the approval is still answerable: the answer resumes the conversation, the agent's ask
/// for the same command is answered at once, and the run completes (the fake provider's demo turn
/// writes its file).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_parks_a_waiting_run_and_the_answer_resumes_it_after_a_restart() {
    let env = env().await;
    let e = &env;
    e.login("box").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let up = || {
        let mut c = e.cmd(&["agent", "up"]);
        c.env("ROLL_AGENT_FAKE", "1");
        let mut child = c.spawn().unwrap();
        let log = lines(&mut child);
        (child, log)
    };
    let online = |want: bool| async move {
        let deadline = Instant::now() + Duration::from_secs(20);
        while e.machines().await[0]["online"].as_bool().unwrap_or(false) != want {
            assert!(Instant::now() < deadline, "never online={want}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let records = |kind: &'static str| async move {
        let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
        state["entities"].as_array().unwrap().iter().filter(|m| m["entity"]["kind"] == kind).map(|m| m["entity"].clone()).collect::<Vec<_>>()
    };

    let (mut daemon, _log) = up();
    online(true).await;
    let project = e.dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let add = json!({ "id": "p1", "command": { "type": "project.add", "path": project, "name": "proj" } });
    let (_, r) = e.req("POST", &path, Some(add)).await;
    let project_id = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let create = json!({ "id": "t1", "command": { "type": "thread.create", "project": project_id, "provider": "fake", "runtime_mode": "ask", "prompt": "write the demo file" } });
    let (s, r) = e.req("POST", &path, Some(create)).await;
    assert_eq!(s.as_u16(), 200, "{r}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !records("request").await.iter().any(|r| r["status"] == "pending") {
        assert!(Instant::now() < deadline, "never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // SIGTERM (`docker stop`, a machine's stop): a clean exit, the run still waiting on roll.
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGTERM) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut daemon, Duration::from_secs(10))).await.unwrap().expect("stopped on SIGTERM");
    assert!(status.success(), "{status:?}");
    online(false).await;
    let thread = records("thread").await.pop().unwrap();
    assert_eq!((thread["status"].as_str(), thread["pending_requests"].as_u64()), (Some("waiting"), Some(1)), "{thread}");
    let request = records("request").await.pop().unwrap();
    assert_eq!(request["status"], "pending", "{request}");
    assert_eq!(records("run").await[0]["status"], "waiting");

    // Woken: the same approval, answered now.
    let (mut daemon, log) = up();
    online(true).await;
    let answer = json!({ "id": "a1", "command": { "type": "request.respond", "request": request["id"], "response": { "type": "decision", "decision": "accept" } } });
    let (s, r) = e.req("POST", &path, Some(answer)).await;
    assert_eq!((s.as_u16(), r["type"].as_str()), (200, Some("ok")), "{r}");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let runs = records("run").await;
        if runs.len() == 1 && runs[0]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline, "never completed: {runs:?} {:?}", log.try_iter().collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let wrote = std::fs::read_to_string(project.join("ROLL_DEMO.md")).unwrap();
    assert!(wrote.contains("I approved it"), "{wrote}");
    assert!(records("request").await.iter().all(|r| r["status"] == "resolved"), "the repeated ask was answered too");
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut daemon, Duration::from_secs(10))).await.unwrap().expect("stopped");
    assert!(status.success(), "{status:?}");
}

/// `roll agent machine set` gives a machine (by name) a role, a colour, tags and a lifetime, and
/// `--keep` takes the lifetime off; `list` shows them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machine_set_marks_a_machine() {
    let e = env().await;
    let (s, v) = e.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "scratch" }))).await;
    assert!(s.is_success(), "{v}");
    let m = |args: &[&str]| {
        let mut v = vec!["--json", "agent", "machine", "--owner", "acme"];
        v.extend_from_slice(args);
        v.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let run = |args: Vec<String>| {
        let e = &e;
        async move {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = e.run(&refs).await;
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        }
    };
    let v = run(m(&["set", "scratch", "--role", "development", "--color", "teal", "--tag", "eu", "--tag", "gpu", "--expires", "24h"])).await;
    assert_eq!(v["appearance"], json!({ "color": "teal", "role": "development", "tags": ["eu", "gpu"] }));
    assert_eq!(v["temporary"]["lifetime"], json!({ "idle_hours": 24 }));
    let v = run(m(&["set", "scratch", "--keep"])).await;
    assert_eq!(v.get("temporary"), None, "{v}");
    let listed = run(m(&["list"])).await;
    assert_eq!(listed[0]["appearance"]["role"], "development");
}

/// An update resolves the machine to its sandbox and reports acceptance without
/// claiming the host has booted it. A duplicate display name is never enough.
#[tokio::test]
async fn machine_update_targets_one_sandbox() {
    use axum::{Json, Router, routing::{get, post}};
    let mut e = env().await;
    let router = Router::new()
        .route("/v1/code/agents/acme/machines", get(|| async { Json(json!([{"id":"mch_a","name":"box"}, {"id":"mch_b","name":"box"}])) }))
        .route("/v1/code/agents/acme/sandboxes", get(|| async { Json(json!({"sandboxes":[{"id":"sbx_b","machine":"mch_b"}]})) }))
        .route("/v1/code/agents/acme/sandboxes/sbx_b/update", post(|| async { Json(json!({"status":"running","image_pending":true,"update_available":false})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    e.api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let args = ["agent", "machine", "--owner", "acme", "update"];
    let ambiguous = e.run(&[&args[..], &["box"]].concat()).await;
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("several machines"));
    let out = e.run(&[&args[..], &["mch_b"]].concat()).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("updating"));
}

/// `roll sandbox run`: this folder on a new sandbox (without its .env and what git ignores), one
/// command, its output and exit code, what it made brought back, and the sandbox deleted, or kept
/// asleep when the command failed. The relay's part is a stand-in; the sandbox's is the daemon's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_time_sandbox_runs_this_folder() {
    use axum::body::Body;
    use axum::extract::{Request, State};
    use axum::http::Method;
    use axum::response::IntoResponse;
    use std::sync::Mutex;
    struct Relay {
        /// What was asked of the sandbox itself, and with what.
        asked: Mutex<Vec<(String, Value)>>,
        port: u16,
        /// Its home.
        home: String,
    }
    async fn relay(State(r): State<Arc<Relay>>, req: Request) -> axum::response::Response {
        let (method, path) = (req.method().clone(), req.uri().path().to_string());
        let boxed = json!({ "id": "sbx_1", "name": "run-1", "status": "running", "machine": "mch_1" });
        let Some(inner) = path.strip_prefix("/v1/code/agents/acme/sandboxes") else { return axum::Json(json!([{ "name": "acme" }])).into_response() };
        if let Some(inner) = inner.strip_prefix("/sbx_1").filter(|i| i.starts_with("/runs") || i.starts_with("/files")) {
            // The daemon's service, with the sandbox's home in this test's folder.
            let query = req.uri().query().unwrap_or_default().replace("~", &r.home);
            let body = axum::body::to_bytes(req.into_body(), 64 << 20).await.unwrap();
            let body = if inner == "/runs" { String::from_utf8(body.to_vec()).unwrap().replace("~/", &format!("{}/", r.home)).into_bytes() } else { body.to_vec() };
            let res = reqwest::Client::new()
                .request(method, format!("http://127.0.0.1:{}{inner}?{query}", r.port))
                .header("host", agent_proto::run_limits::HOST)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap();
            return (res.status(), Body::from(res.bytes().await.unwrap())).into_response();
        }
        if method != Method::GET {
            let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
            r.asked.lock().unwrap().push((format!("{method} {inner}"), serde_json::from_slice(&body).unwrap_or(Value::Null)));
        }
        axum::Json(json!({ "sandbox": boxed, "sandboxes": [boxed] })).into_response()
    }
    let mut e = env().await;
    let home = e.dir.path().join("sandbox");
    std::fs::create_dir(&home).unwrap();
    let port = Arc::new(agent_host::runs::Runs::default()).port().await.unwrap();
    let r = Arc::new(Relay { asked: Mutex::default(), port, home: home.to_string_lossy().into_owned() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    e.api = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(relay).with_state(r.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let app = e.dir.path().join("app");
    std::fs::create_dir_all(app.join("skipped")).unwrap();
    for (f, text) in [("in.txt", "hello"), (".env", "KEY=secret"), (".gitignore", "skipped/"), ("skipped/x", "x")] {
        std::fs::write(app.join(f), text).unwrap();
    }

    let build = "ls -A; mkdir -p out && tr a-z A-Z < in.txt > out/up.txt; echo \"$KIND\" >&2; exit $CODE";
    let args = |code: &'static str| ["sandbox", "run", "--dir", "app", "--get", "out", "--env", "KIND=release", "--env", code, "--", build];
    let out = e.run(&args("CODE=0")).await;
    let (said, err) = (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned());
    assert_eq!((out.status.code(), said.as_str()), (Some(0), ".gitignore\nin.txt\n"), "{err}");
    assert!(err.contains("release") && err.contains("not sent: .env"), "{err}");
    assert_eq!(std::fs::read_to_string(app.join("out/up.txt")).unwrap(), "HELLO");
    let asked = std::mem::take(&mut *r.asked.lock().unwrap());
    assert_eq!(asked.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), ["POST ", "DELETE /sbx_1"]);
    assert_eq!((&asked[0].1["temporary"], &asked[0].1["idle_minutes"]), (&json!({ "idle_hours": 1 }), &json!(5)));

    // It failed: its exit code, and the sandbox left to look at.
    let out = e.run(&args("CODE=7")).await;
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert!(err.contains("kept for an hour"), "{err}");
    assert_eq!(r.asked.lock().unwrap().iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), ["POST ", "POST /sbx_1/stop"]);
}

/// `roll agent automation …` drives the automation routes: create from a file, list, get,
/// disable and enable, run (waiting for the run, exit 1 unless it succeeded), runs, show,
/// test, catalog, delete; an unknown automation name fails with exit 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automation_commands_drive_the_routes() {
    let e = env().await;
    let spec = e.dir.path().join("spec.json");
    std::fs::write(&spec, json!({ "name": "Hello", "trigger": { "type": "manual" }, "steps": [{ "id": "hi", "kind": "notify", "config": { "title": "hi {{event.data.input.who}}" } }] }).to_string()).unwrap();
    let spec = spec.to_str().unwrap().to_string();
    let a = |args: &[&str]| {
        let mut v = vec!["agent", "automation", "--owner", "acme"];
        v.extend_from_slice(args);
        v.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let run = |args: Vec<String>| {
        let e = &e;
        async move {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            e.run(&refs).await
        }
    };
    let out = run(a(&["create", &spec])).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("created aut_"), "{}", String::from_utf8_lossy(&out.stdout));
    let out = run(a(&["list"])).await;
    assert!(String::from_utf8_lossy(&out.stdout).contains("Hello"), "{}", String::from_utf8_lossy(&out.stdout));
    let mut json_args = vec!["--json".to_string()];
    json_args.extend(a(&["get", "Hello"]));
    let got: Value = serde_json::from_slice(&run(json_args).await.stdout).unwrap();
    assert_eq!(got["name"], "Hello");
    for c in ["disable", "enable"] {
        assert!(run(a(&[c, "Hello"])).await.status.success(), "{c}");
    }
    let out = run(a(&["run", "Hello", "--input", r#"{"who":"ada"}"#, "--wait"])).await;
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let printed = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(printed.contains("succeeded"), "{printed}");
    let rid = printed.split_whitespace().next().unwrap().to_string();
    let mut json_args = vec!["--json".to_string()];
    json_args.extend(a(&["runs", "--automation", "Hello"]));
    let runs: Value = serde_json::from_slice(&run(json_args).await.stdout).unwrap();
    assert_eq!(runs[0]["id"], rid.as_str());
    let out = run(a(&["show", &rid])).await;
    assert!(String::from_utf8_lossy(&out.stdout).contains("hi"), "{}", String::from_utf8_lossy(&out.stdout));
    // --data is the event's data as a trigger would send it.
    let out = run(a(&["run", "Hello", "--data", r#"{"title":"main is red"}"#, "--wait"])).await;
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let with_data = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_string();
    let mut json_args = vec!["--json".to_string()];
    json_args.extend(a(&["show", &with_data]));
    let shown: Value = serde_json::from_slice(&run(json_args).await.stdout).unwrap();
    assert_eq!(shown["event"]["data"]["title"], "main is red", "{shown}");
    let event = e.dir.path().join("event.json");
    std::fs::write(&event, json!({ "source": "manual", "kind": "run", "data": { "input": { "who": "bo" } } }).to_string()).unwrap();
    let mut json_args = vec!["--json".to_string()];
    json_args.extend(a(&["test", &spec, event.to_str().unwrap()]));
    let tested: Value = serde_json::from_slice(&run(json_args).await.stdout).unwrap();
    assert_eq!(tested["steps"][0]["config"]["title"], "hi bo");
    let cat: Value = serde_json::from_slice(&run(a(&["catalog"])).await.stdout).unwrap();
    assert!(cat["steps"].as_array().unwrap().iter().any(|s| s["kind"] == "agent.start"));
    let out = run(a(&["get", "Nope"])).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no automation named"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(run(a(&["delete", "Hello"])).await.status.success());
    let out = run(a(&["list"])).await;
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Hello"));
}

/// Chat ops end to end (docs/code/chatops.md, "The key flow"): the real daemon runs the fake
/// provider's turn, which asks to run a command; `slack.status` posts the thread's status and the
/// approval as buttons to a mock Slack; a signed click on Approve answers it through
/// `request.respond`; the turn finishes and the status says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slack_button_answers_the_fake_providers_approval() {
    use agent_proto::automation::{AutomationId, AutomationRunId, Step};
    use code_control::agents::automations::{OwnerRef, StepContext, StepOutcome};

    // A mock Slack Web API that records what it's sent.
    let calls: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Default::default();
    let slack = {
        let calls = calls.clone();
        let n = Arc::new(std::sync::atomic::AtomicU64::new(0));
        axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let (calls, n) = (calls.clone(), n.clone());
            async move {
                let b: Value = serde_json::from_str(&body).unwrap_or(Value::String(body));
                let method = uri.path().trim_start_matches('/').to_string();
                calls.lock().unwrap().push((method.clone(), b.clone()));
                let ts = format!("1700000000.{:06}", n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
                axum::Json(match method.as_str() {
                    "oauth.v2.access" => json!({ "ok": true, "access_token": "xoxb-e2e", "token_type": "bot", "bot_user_id": "UBOT", "app_id": "A1", "scope": "chat:write", "team": { "id": "T1", "name": "Acme" }, "authed_user": { "id": "UADA" } }),
                    "chat.postMessage" => json!({ "ok": true, "channel": b["channel"], "ts": ts }),
                    "chat.update" => json!({ "ok": true, "channel": b["channel"], "ts": b["ts"] }),
                    _ => json!({ "ok": true }),
                })
            }
        })
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slack_base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, slack).await.unwrap() });
    let e = &env_with(|c| c.review.secret_key = Some("0123456789abcdef0123456789abcdef".into())).await;
    let code = e._code.clone();
    const SIGNING: &str = "e2e-signing-secret";
    let cfg = code_control::chatops::SlackConfig {
        client_id: "1.2".into(),
        client_secret: "s".into(),
        signing_secret: SIGNING.into(),
        api_base: slack_base,
        authorize_url: "https://slack.com/oauth/v2/authorize".into(),
    };
    code_control::chatops::enable(&code, Some(cfg), None).unwrap();

    // The owner connects the workspace, and has an automation (as the engine would save it).
    let (_, v) = e.req("POST", "/v1/code/agents/acme/integrations/slack/install", None).await;
    let state = v["url"].as_str().unwrap().split("state=").nth(1).unwrap().split('&').next().unwrap().to_string();
    // The callback sends the browser on to the dashboard: not followed here.
    let no_redirects = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let r = no_redirects.get(format!("{}/v1/code/chat/slack/oauth?code=c&state={state}", e.api)).send().await.unwrap();
    assert_eq!(r.status(), 303);
    assert!(r.headers()["location"].to_str().unwrap().contains("connected=Acme"), "{:?}", r.headers());
    let owner_id = code.db.owner("acme").unwrap().unwrap().id;
    let spec = json!({ "name": "/roll in Slack", "trigger": { "type": "integration", "source": "slack", "events": ["command"] }, "steps": [{ "id": "say", "kind": "notify", "config": { "title": "heard" } }] });
    let (s, v) = e.req("POST", "/v1/code/agents/acme/automations", Some(spec)).await;
    assert_eq!(s, 201, "{v}");
    let automation = v["automation"]["id"].as_str().unwrap().to_string();

    // A machine with the fake provider, and a thread whose turn waits on an approval.
    e.login("box").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let mut c = e.cmd(&["agent", "up"]);
    c.env("ROLL_AGENT_FAKE", "1");
    let mut daemon = c.spawn().unwrap();
    let log = lines(&mut daemon);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !e.machines().await[0]["online"].as_bool().unwrap_or(false) {
        assert!(Instant::now() < deadline, "never online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let project = e.dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let (_, r) = e.req("POST", &path, Some(json!({ "id": "p1", "command": { "type": "project.add", "path": project, "name": "proj" } }))).await;
    let project_id = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let create = json!({ "id": "t1", "command": { "type": "thread.create", "project": project_id, "provider": "fake", "runtime_mode": "ask", "prompt": "write the demo file" } });
    let (_, r) = e.req("POST", &path, Some(create)).await;
    let thread = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let records = |kind: &'static str| async move {
        let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
        state["entities"].as_array().unwrap().iter().filter(|m| m["entity"]["kind"] == kind).map(|m| m["entity"].clone()).collect::<Vec<_>>()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !records("request").await.iter().any(|r| r["status"] == "pending") {
        assert!(Instant::now() < deadline, "never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The status step, as the engine runs it after `/roll` in C1.
    let step = |state: Value| {
        let s: Step = serde_json::from_value(json!({ "id": "status", "kind": "slack.status", "config": { "machine": machine, "thread": thread } })).unwrap();
        let ctx = json!({ "event": { "source": "slack", "kind": "command", "data": { "team": "T1", "channel": "C1", "thread_ts": null } }, "steps": {} });
        StepContext::new(code.clone(), OwnerRef { id: owner_id.clone(), name: "acme".into() }, AutomationId(automation.clone()), "e2e".into(), None, AutomationRunId("arn_e2e".into()), s, 1, ctx, state, code_sql::now_ms())
    };
    let kind = code.automations.registry.step("slack.status").unwrap();
    let mut ctx = step(Value::Null);
    assert!(matches!(kind.run(&mut ctx).await, StepOutcome::Wait { .. }));
    let card = calls.lock().unwrap().iter().filter(|c| c.0 == "chat.postMessage").nth(1).cloned().expect("a request card").1;
    assert!(card.to_string().contains("tee ROLL_DEMO.md"), "{card}");
    let approve = card["blocks"].as_array().unwrap().iter().filter(|b| b["type"] == "actions").flat_map(|b| b["elements"].as_array().unwrap().clone()).find(|b| b["text"]["text"] == "Approve").unwrap();

    // The click, signed as Slack signs it.
    let payload = json!({ "type": "block_actions", "team": { "id": "T1" }, "user": { "id": "UADA", "username": "ada" }, "channel": { "id": "C1" },
        "message": { "ts": "1700000000.000002" }, "trigger_id": "trig-1", "actions": [{ "type": "button", "action_id": approve["action_id"], "block_id": "roll.choices", "value": approve["value"] }] });
    let body = format!("payload={}", urlencoding::encode(&payload.to_string()));
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let r = e.http.post(format!("{}/v1/code/chat/slack/interactions", e.api))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("x-slack-request-timestamp", ts.to_string())
        .header("x-slack-signature", code_chat::slack::sign(SIGNING, ts, body.as_bytes()))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // The turn goes on and finishes; the file is written.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let runs = records("run").await;
        if runs.iter().any(|r| r["status"] == "completed") && records("thread").await[0]["status"] == "idle" {
            break;
        }
        assert!(Instant::now() < deadline, "never completed: {runs:?} {:?}", log.try_iter().collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(project.join("ROLL_DEMO.md").exists());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !calls.lock().unwrap().iter().any(|c| c.0 == "chat.update" && c.1.to_string().contains("Answered by")) {
        assert!(Instant::now() < deadline, "the card says who answered");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Answering the fake's repeated ask (it asks again after the first answer) the same way.
    for r in records("request").await.into_iter().filter(|r| r["status"] == "pending") {
        let answer = json!({ "id": format!("a-{}", r["id"].as_str().unwrap()), "command": { "type": "request.respond", "request": r["id"], "response": { "type": "decision", "decision": "accept" } } });
        e.req("POST", &path, Some(answer)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let out = loop {
        let mut ctx2 = step(ctx.state().clone());
        match kind.run(&mut ctx2).await {
            StepOutcome::Done(out) => break out,
            StepOutcome::Wait { .. } => ctx = ctx2,
            other => panic!("{other:?}"),
        }
        assert!(Instant::now() < deadline, "the status never finished");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(out["status"], "done", "{out}");
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut daemon, Duration::from_secs(10))).await.unwrap().expect("stopped");
    assert!(status.success(), "{status:?}");
}

/// Every file under `dir` that holds `needle`.
fn files_holding(dir: &std::path::Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())) {
                found.push(path);
            }
        }
    }
    found
}

/// Endpoints end to end (docs/code/agents.md, "Endpoints"): a key sealed to the daemon of
/// `roll agent up` (as the browser seals it) crosses the relay as ciphertext only, so nothing the
/// relay keeps or the daemon prints holds it; the daemon lists the endpoint's models (a mock
/// CLIProxyAPI on loopback) and the fake provider's process gets the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_endpoint_key_sealed_to_the_daemon_reaches_the_fake_provider_and_nothing_else() {
    const KEY: &str = "sk-e2e-endpoint-7f3a9c41";
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(|headers: axum::http::HeaderMap| async move {
            let ok = headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {KEY}"));
            if ok {
                axum::Json(json!({ "object": "list", "data": [{ "id": "gemini-2.5-pro" }, { "id": "gpt-5.5" }] })).into_response()
            } else {
                axum::http::StatusCode::UNAUTHORIZED.into_response()
            }
        }),
    );
    use axum::response::IntoResponse;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let env = env().await;
    let e = &env;
    e.login("box").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let mut c = e.cmd(&["agent", "up"]);
    c.env("ROLL_AGENT_FAKE", "1");
    let mut daemon = c.spawn().unwrap();
    let log = lines(&mut daemon);
    let info = |f: fn(&Value) -> bool, what: &'static str| async move {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let m = e.machines().await.pop().unwrap_or_default();
            if m["online"].as_bool() == Some(true) && f(&m["info"]) {
                return m["info"].clone();
            }
            assert!(Instant::now() < deadline, "never {what}: {m}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let seal_key = info(|i| i["seal_key"].is_string(), "said its seal key").await["seal_key"].as_str().unwrap().to_string();

    // The relay refuses what isn't a sealed box before it reaches the machine.
    let raw = json!({ "id": "e0", "command": { "type": "endpoint.set", "endpoint": { "id": "cliproxy", "name": "CLIProxyAPI", "kind": "cliproxy", "base_url": mock },
        "key": { "type": "set", "sealed": { "v": 1, "epk": "x", "nonce": "y", "ct": KEY } } } });
    let (s, r) = e.req("POST", &path, Some(raw)).await;
    assert_eq!(s.as_u16(), 400, "{r}");

    let sealed = agent_host::endpoints::seal(&seal_key, "cliproxy", KEY).unwrap();
    let set = json!({ "id": "e1", "command": { "type": "endpoint.set",
        "endpoint": { "id": "cliproxy", "name": "CLIProxyAPI", "kind": "cliproxy", "base_url": mock, "providers": ["fake"] },
        "key": { "type": "set", "sealed": sealed } } });
    let (s, r) = e.req("POST", &path, Some(set)).await;
    assert_eq!((s.as_u16(), r["type"].as_str()), (200, Some("ok")), "{r}");
    let listed = info(|i| i["settings"]["endpoints"][0]["models"].as_array().is_some_and(|m| m.len() == 2), "listed the endpoint's models").await;
    assert_eq!(listed["settings"]["endpoints"][0]["key"], "sealed");
    let fake = listed["providers"].as_array().unwrap().iter().find(|p| p["id"] == "fake").unwrap().clone();
    assert_eq!(fake["detail"], "via CLIProxyAPI", "{fake}");
    assert!(fake["models"].as_array().unwrap().iter().any(|m| m["id"] == "gemini-2.5-pro" && m["via"] == "CLIProxyAPI"), "{fake}");

    // The provider's process gets the key: the fake answers with its SHA-256.
    let project = e.dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let (_, r) = e.req("POST", &path, Some(json!({ "id": "p1", "command": { "type": "project.add", "path": project, "name": "proj" } }))).await;
    let project_id = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let probe = agent_host::provider::fake::ENV_PROBE;
    let create = json!({ "id": "t1", "command": { "type": "thread.create", "project": project_id, "provider": "fake", "runtime_mode": "ask", "prompt": probe } });
    let (s, r) = e.req("POST", &path, Some(create)).await;
    assert_eq!(s.as_u16(), 200, "{r}");
    let want = agent_host::provider::fake::env_report(&[("ANTHROPIC_AUTH_TOKEN".into(), KEY.into())]);
    let thread = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let deadline = Instant::now() + Duration::from_secs(20);
    let answer = loop {
        let (_, state) = e.req("GET", &format!("/v1/code/agents/acme/state?threads={thread}"), None).await;
        let text = state["entities"].as_array().unwrap().iter().filter_map(|m| m["entity"]["body"]["text"].as_str()).find(|t| t.contains("ANTHROPIC_AUTH_TOKEN")).map(str::to_string);
        if let Some(t) = text {
            break t;
        }
        assert!(Instant::now() < deadline, "the fake never answered the probe: {:?}", state["entities"].as_array().unwrap().iter().filter(|m| m["entity"]["kind"] != "project").map(|m| m["entity"].clone()).collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(answer.lines().any(|l| l == want), "{answer}");
    assert!(answer.contains(&format!("ANTHROPIC_BASE_URL={mock}")), "{answer}");

    // Nothing roll's side keeps holds the key: the relay's database and objects, its state, and
    // what the daemon printed.
    let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
    assert!(!state.to_string().contains(KEY));
    assert_eq!(files_holding(&e.dir.path().join("home"), KEY), Vec::<PathBuf>::new());
    assert_eq!(files_holding(&e.dir.path().join("objects"), KEY), Vec::<PathBuf>::new());
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut daemon, Duration::from_secs(10))).await.unwrap().expect("stopped");
    assert!(status.success(), "{status:?}");
    let printed: Vec<String> = log.try_iter().collect();
    assert!(!printed.iter().any(|l| l.contains(KEY)), "{printed:?}");
    // The daemon keeps it, in its own private database.
    let db = e.data.join("agent.db");
    assert_eq!(std::fs::metadata(&db).unwrap().permissions().mode() & 0o777, 0o600);
}

/// roll's model gateway end to end (docs/code/gateway.md): `roll agent up` hosts it in front of a
/// mock Anthropic upstream on loopback (its key sealed to the daemon for that upstream), the owner
/// joins the same machine through the relay route (the daemon mints a client key sealed to itself
/// as its `roll-gateway` endpoint key), and the fake provider's Messages request goes through the
/// gateway with that key. The upstream sees its own key, never the client's; usage is counted by
/// the thread; and neither key is in anything the relay keeps or the daemon prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fake_provider_talks_through_the_gateway_its_daemon_hosts() {
    use axum::response::IntoResponse;
    use std::net::{Ipv4Addr, SocketAddr};
    const UPSTREAM_KEY: &str = "sk-ant-e2e-gateway-91c4d2";
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let app = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(move |headers: axum::http::HeaderMap, body: axum::Json<Value>| {
            let log = log.clone();
            async move {
                let key = headers.get("x-api-key").or_else(|| headers.get("authorization")).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                log.lock().unwrap().push(key.clone());
                if !key.contains(UPSTREAM_KEY) {
                    return axum::http::StatusCode::UNAUTHORIZED.into_response();
                }
                axum::Json(json!({ "id": "msg_e2e", "type": "message", "role": "assistant", "model": body.0["model"], "content": [{ "type": "text", "text": "ok from upstream" }],
                    "stop_reason": "end_turn", "stop_sequence": null, "usage": { "input_tokens": 21, "output_tokens": 4 } }))
                .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let port = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap().local_addr().unwrap().port();
    let gateway_url = format!("http://{}", SocketAddr::from((Ipv4Addr::LOCALHOST, port)));

    let env = env().await;
    let e = &env;
    e.login("studio").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let mut c = e.cmd(&["agent", "up"]);
    c.env("ROLL_AGENT_FAKE", "1");
    let mut daemon = c.spawn().unwrap();
    let printed = lines(&mut daemon);
    let info = |f: Box<dyn Fn(&Value) -> bool + Send>, what: &'static str| async move {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let m = e.machines().await.pop().unwrap_or_default();
            if m["online"].as_bool() == Some(true) && f(&m["info"]) {
                return m["info"].clone();
            }
            assert!(Instant::now() < deadline, "never {what}: {m}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let seal_key = info(Box::new(|i| i["seal_key"].is_string()), "said its seal key").await["seal_key"].as_str().unwrap().to_string();

    // The owner sets the gateway up on this machine, and its upstream's key.
    let settings = json!({ "enabled": true, "port": port, "upstreams": [{ "id": "anthropic", "name": "Anthropic", "kind": "anthropic_compatible",
        "base_url": upstream, "models": ["claude-*"], "allow_private": true }] });
    let (s, r) = e.req("POST", &path, Some(json!({ "id": "g1", "command": { "type": "gateway.configure", "settings": settings } }))).await;
    assert_eq!((s.as_u16(), r["type"].as_str()), (200, Some("ok")), "{r}");
    let sealed = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::upstream_key_context("anthropic"), UPSTREAM_KEY).unwrap();
    let (s, r) = e.req("POST", &path, Some(json!({ "id": "g2", "command": { "type": "gateway.key", "upstream": "anthropic", "key": { "type": "set", "sealed": sealed } } }))).await;
    assert_eq!((s.as_u16(), r["type"].as_str()), (200, Some("ok")), "{r}");
    info(Box::new(|i| i["settings"]["gateway"]["run"]["state"] == "running" && i["settings"]["gateway"]["keys"][0]["key"] == "sealed"), "ran the gateway").await;

    // The plan, then this machine joins it (through loopback: it's the host).
    let plan = json!({ "host": machine, "urls": [{ "label": "This computer", "url": gateway_url }], "fallback": true, "acknowledged_at": 1 });
    let (s, r) = e.req("PUT", "/v1/code/agents/acme/gateway", Some(plan)).await;
    assert_eq!(s.as_u16(), 200, "{r}");
    let (s, r) = e.req("POST", "/v1/code/agents/acme/gateway/members", Some(json!({ "machine": machine, "providers": ["fake"] }))).await;
    assert_eq!(s.as_u16(), 200, "{r}");
    assert!(r["members"][0]["client"].as_str().is_some_and(|c| c.starts_with("gwc_")), "{r}");
    let joined = info(Box::new(|i| i["settings"]["endpoints"].as_array().is_some_and(|l| l.iter().any(|ep| ep["id"] == "roll-gateway" && ep["key"] == "sealed"))), "joined").await;
    let fake = joined["providers"].as_array().unwrap().iter().find(|p| p["id"] == "fake").unwrap().clone();
    assert_eq!(fake["detail"], "via roll gateway on studio", "{fake}");

    // The fake provider's request goes through the gateway.
    let project = e.dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let (_, r) = e.req("POST", &path, Some(json!({ "id": "p1", "command": { "type": "project.add", "path": project, "name": "proj" } }))).await;
    let project_id = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let probe = agent_host::provider::fake::GATEWAY_PROBE;
    let create = json!({ "id": "t1", "command": { "type": "thread.create", "project": project_id, "provider": "fake", "runtime_mode": "ask", "prompt": probe } });
    let (s, r) = e.req("POST", &path, Some(create)).await;
    assert_eq!(s.as_u16(), 200, "{r}");
    let thread = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    let answer = loop {
        let (_, state) = e.req("GET", &format!("/v1/code/agents/acme/state?threads={thread}"), None).await;
        let text = state["entities"].as_array().unwrap().iter().filter_map(|m| m["entity"]["body"]["text"].as_str()).find(|t| t.starts_with("gateway:")).map(str::to_string);
        if let Some(t) = text {
            break t;
        }
        assert!(Instant::now() < deadline, "the fake never answered the probe");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(answer, "gateway: 200 ok from upstream");
    {
        let keys = seen.lock().unwrap();
        assert!(!keys.is_empty() && keys.iter().all(|k| k.contains(UPSTREAM_KEY)), "the upstream got its own key: {keys:?}");
        assert!(!keys.iter().any(|k| k.contains("rgk_")), "never the client's");
    }
    // Usage was counted by the thread.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (s, r) = e.req("POST", &path, Some(json!({ "id": "u1", "command": { "type": "gateway.usage", "from": 0, "to": 4_000_000_000_000u64, "by": "thread" } }))).await;
        assert_eq!(s.as_u16(), 200, "{r}");
        if let Some(row) = r["rows"].as_array().and_then(|rows| rows.iter().find(|row| row["key"] == thread.as_str())) {
            assert_eq!((row["input_tokens"].as_u64(), row["output_tokens"].as_u64()), (Some(21), Some(4)), "{row}");
            break;
        }
        assert!(Instant::now() < deadline, "no usage for {thread}: {r}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Neither key is in anything the relay keeps, its state, or what the daemon printed.
    let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
    for needle in [UPSTREAM_KEY, "rgk_"] {
        assert!(!state.to_string().contains(needle), "{needle}");
        assert_eq!(files_holding(&e.dir.path().join("home"), needle), Vec::<PathBuf>::new(), "{needle}");
        assert_eq!(files_holding(&e.dir.path().join("objects"), needle), Vec::<PathBuf>::new(), "{needle}");
    }
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut daemon, Duration::from_secs(10))).await.unwrap().expect("stopped");
    assert!(status.success(), "{status:?}");
    let printed: Vec<String> = printed.try_iter().collect();
    assert!(!printed.iter().any(|l| l.contains(UPSTREAM_KEY) || l.contains("rgk_")), "{printed:?}");
    // The gateway's own database holds only the client key's hash (the daemon keeps the key
    // itself as its endpoint's, in its private agent.db).
    assert_eq!(files_holding(&e.data.join("gateway"), "rgk_"), Vec::<PathBuf>::new());
}

/// roll bots end to end (docs/code/bots.md §5.2, §7): a bot whose home is a real `roll agent up`
/// (the fake providers) gets a chat; roll clones the repo there with the bot's own grant, starts
/// the turn (`bot.start`) on a `bot/rev/…` branch, and the provider answers through roll code's
/// `report` MCP tool with the turn's token, which ends the turn as done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bots_turn_runs_on_its_home_and_reports_through_mcp() {
    let e = &env().await;
    e._code.automations.set_tick(Duration::from_millis(50));
    let (s, v) = e.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" }))).await;
    assert!(s.is_success(), "{v}");
    let (s, v) = e.req("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "init", "files": { "README.md": { "content": "# web\n" } } }))).await;
    assert!(s.is_success(), "{v}");
    e.login("box").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let mut c = e.cmd(&["agent", "up"]);
    c.env("ROLL_AGENT_FAKE", "1");
    let mut daemon = c.spawn().unwrap();
    let log = lines(&mut daemon);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !e.machines().await[0]["info"]["providers"].as_array().is_some_and(|p| p.iter().any(|p| p["id"] == "claude")) {
        assert!(Instant::now() < deadline, "never online with its providers: {:?}", e.machines().await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let bot = json!({ "handle": "rev", "provider": "claude", "home": { "kind": "machine", "id": machine }, "instructions": "", "credential": "owner_plan", "access": [{ "repo": "acme/web", "level": "write" }] });
    let (s, v) = e.req("POST", "/v1/code/agents/acme/bots", Some(bot)).await;
    assert_eq!(s, 201, "{v}");
    let (s, v) = e.req("POST", "/v1/code/agents/acme/bots/rev/chat", Some(json!({ "message": "say hello", "key": "k1" }))).await;
    assert_eq!(s, 201, "{v}");
    let session = "/v1/code/agents/acme/bots/rev/chat";
    let deadline = Instant::now() + Duration::from_secs(60);
    let v = loop {
        let (_, v) = e.req("GET", session, None).await;
        if matches!(v["turns"][0]["state"].as_str(), Some("done" | "failed")) {
            break v;
        }
        if Instant::now() > deadline {
            let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
            let runs = e._code.db.sql().query("SELECT status, json || private FROM automation_runs", [] as [&str; 0], |r| Ok(format!("{}: {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap_or_default();
            panic!("the turn never ended: {v}\n{state}\n{runs:?}\n{}", log.try_iter().collect::<Vec<_>>().join("\n"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let turn = &v["turns"][0];
    assert_eq!((turn["state"].as_str(), turn["report"]["status"].as_str()), (Some("done"), Some("done")), "{v}");
    assert!(turn["report"]["summary"].as_str().is_some_and(|s| s.contains("echo: say hello")), "{v}");
    // The provider asks mid-run. Answer through the bot's chat, then check its report actually
    // reflects the choice. The question and answer stay on this turn.
    let (s, v) = e.req("POST", session, Some(json!({ "message": "roll:ask plan a feature", "key": "k2" }))).await;
    assert_eq!(s, 201, "{v}");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut answered = false;
    loop {
        let (_, chat) = e.req("GET", session, None).await;
        let question = &chat["requests"][0];
        if !answered && question["state"] == "open" {
            let path = format!("/v1/code/agents/acme/bots/requests/{}/answer", question["id"].as_str().unwrap());
            let (s, v) = e.req("POST", &path, Some(json!({ "text": "Stop here" }))).await;
            assert_eq!(s, 200, "{v}");
            answered = true;
        }
        let turn = &chat["turns"][1];
        if turn["state"] == "done" {
            assert_eq!(chat["turns"].as_array().unwrap().len(), 2);
            // The mirror can confirm the choice before the HTTP handler stores the typed words.
            assert_eq!(question["state"], "answered", "{question}");
            let answer = &question["answer"];
            let label = question["options"].as_array().unwrap().iter().find(|o| o["id"] == answer["option"]).and_then(|o| o["label"].as_str());
            assert_eq!(answer["text"].as_str().or(label), Some("Stop here"), "{question}");
            assert!(turn["reply"].as_str().is_some_and(|s| s.starts_with("Stopped here, as asked")), "{chat}");
            break;
        }
        assert!(Instant::now() < deadline && turn["state"] != "failed", "the bot didn't continue after the answer: {chat}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The thread is on the home, in a worktree on the bot's own branch.
    let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
    let threads: Vec<&Value> = state["entities"].as_array().unwrap().iter().map(|m| &m["entity"]).filter(|t| t["kind"] == "thread").collect();
    assert!(threads.iter().any(|t| t["worktree"]["branch"].as_str().is_some_and(|b| b.starts_with("bot/rev/"))), "{threads:?}");
    daemon.kill().unwrap();
    let _ = daemon.wait();
}

/// `roll code bot pool` end to end (docs/code/bots.md §6.3, §11): a machine whose `config.toml`
/// names a "proxy" (a script that sleeps; CLIProxyAPI's management API is a fake on loopback)
/// hosts the org's pool; `create` sets it up there, `add` prints the provider's sign-in link,
/// reads the address the provider sends to from stdin, seals it to that machine for this sign-in
/// and the account appears; `cap` and `remove` reach the proxy. The address's code goes to the
/// proxy and nowhere else: not the relay's database or objects, not what roll or the daemon print.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pool_commands_add_an_account_sealed_to_the_pool_machine() {
    use axum::http::{Method, StatusCode, Uri};
    const CODE: &str = "CODE-SECRET-5150";
    let seen: Arc<std::sync::Mutex<Vec<(String, String, Value)>>> = Arc::default();
    let creds: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
    let (log_seen, creds2) = (seen.clone(), creds.clone());
    let handler = move |method: Method, uri: Uri, body: axum::body::Bytes| {
        let (seen, creds) = (log_seen.clone(), creds2.clone());
        async move {
            let path = uri.path().trim_start_matches("/v8/management").to_string();
            let query = uri.query().unwrap_or_default().to_string();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.lock().unwrap().push((method.to_string(), path.clone(), body.clone()));
            let mut creds = creds.lock().unwrap();
            let ok = (StatusCode::OK, axum::Json(json!({ "status": "ok" })));
            match (method.as_str(), path.as_str()) {
                ("GET", "/credentials") => (StatusCode::OK, axum::Json(json!({ "files": *creds }))),
                ("GET", "/oauth/auth-url") => (StatusCode::OK, axum::Json(json!({ "url": "https://claude.ai/oauth/authorize?state=st-9", "state": "st-9" }))),
                ("POST", "/oauth/callback") => {
                    creds.push(json!({ "id": "claude-org.json", "name": "claude-org.json", "type": "claude", "provider": "claude", "disabled": false, "unavailable": false, "quota": { "signals": {} } }));
                    ok
                }
                ("GET", "/oauth/status") => (StatusCode::OK, axum::Json(json!({ "status": "ok", "auth_id": "claude-org.json" }))),
                ("DELETE", "/credentials") => {
                    creds.retain(|c| format!("name={}", c["name"].as_str().unwrap_or_default()) != query);
                    ok
                }
                _ => ok,
            }
        }
    };
    let app = axum::Router::new().route("/v8/management/{*rest}", axum::routing::any(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let env = env().await;
    let e = &env;
    let proxy = e.dir.path().join("proxy.sh");
    std::fs::write(&proxy, "#!/bin/sh\nexec sleep 600\n").unwrap();
    std::fs::set_permissions(&proxy, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = std::fs::read_to_string(e.data.join("config.toml")).unwrap();
    std::fs::write(e.data.join("config.toml"), format!("{config}\n[pool]\nproxy = {:?}\nport = {port}\n", proxy.to_str().unwrap())).unwrap();
    e.login("box").await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&e.login).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let mut c = e.cmd(&["agent", "up"]);
    c.env("ROLL_AGENT_FAKE", "1");
    let mut daemon = c.spawn().unwrap();
    let log = lines(&mut daemon);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !e.machines().await.first().is_some_and(|m| m["online"] == true && m["info"]["seal_key"].is_string()) {
        assert!(Instant::now() < deadline, "never online: {:?}", e.machines().await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let out = |o: &Output| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));

    let o = e.run(&["code", "bot", "pool", "acme", "create", "--machine", &machine]).await;
    assert!(o.status.success() && out(&o).contains("pool on box: ready"), "{}", out(&o));
    // The operator isn't a person: it adds the org's own accounts.
    let (s, v) = e.req("PATCH", "/v1/code/agents/acme/bots/pool", Some(json!({ "join_policy": "org_accounts" }))).await;
    assert!(s.is_success(), "{v}");

    let mut add = e.cmd(&["code", "bot", "pool", "acme", "add", "claude"]);
    add.stdin(Stdio::piped());
    let o = tokio::task::spawn_blocking(move || {
        let mut child = add.spawn().unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(format!("http://localhost:54545/callback?code={CODE}&state=st-9\n").as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(o.status.success(), "{}", out(&o));
    assert!(out(&o).contains("https://claude.ai/oauth/authorize?state=st-9") && out(&o).contains("added acme's Claude"), "{}", out(&o));
    let callback: Vec<Value> = seen.lock().unwrap().iter().filter(|(m, p, _)| m == "POST" && p == "/oauth/callback").map(|(_, _, b)| b.clone()).collect();
    assert_eq!(callback.len(), 1, "{callback:?}");
    assert!(callback[0]["redirect_url"].as_str().is_some_and(|u| u.contains(CODE)), "{callback:?}");

    let pool = e.json_of(&["code", "bot", "pool", "acme"]).await;
    let account = pool["accounts"][0]["id"].as_str().unwrap_or_else(|| panic!("{pool}")).to_string();
    let o = e.run(&["code", "bot", "pool", "acme", "cap", &account, "40"]).await;
    assert!(o.status.success() && out(&o).contains("cap 40%"), "{}", out(&o));
    let o = e.run(&["code", "bot", "pool", "acme", "remove", &account]).await;
    assert!(o.status.success(), "{}", out(&o));
    assert!(creds.lock().unwrap().is_empty(), "the proxy deleted its sign-in");
    assert!(e.json_of(&["code", "bot", "pool", "acme"]).await["accounts"].as_array().unwrap().is_empty());

    // The code went to the proxy and nowhere else.
    let (_, state) = e.req("GET", "/v1/code/agents/acme/state", None).await;
    assert!(!state.to_string().contains(CODE));
    assert_eq!(files_holding(&e.dir.path().join("home"), CODE), Vec::<PathBuf>::new());
    assert_eq!(files_holding(&e.dir.path().join("objects"), CODE), Vec::<PathBuf>::new());
    // SAFETY: signalling the child this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGINT) };
    let status = tokio::task::spawn_blocking(move || wait_for(&mut daemon, Duration::from_secs(10))).await.unwrap().expect("stopped");
    assert!(status.success(), "{status:?}");
    let printed: Vec<String> = log.try_iter().collect();
    assert!(!printed.iter().any(|l| l.contains(CODE)), "{printed:?}");
}

/// `roll connect` (docs/code/gateway.md, "The public address"): the key read from stdin (never an
/// argument), its gateway asked of roll (a fake `/v1/connect`), then Claude Code's settings (a link
/// to a dotfiles copy here, written through and left a link), Codex's config, opencode's and the
/// shell's startup file set up, the key only in Claude Code's settings and a 0600 file Codex and
/// opencode read through an environment variable, never in what's printed. `--undo` puts every
/// file back as it was, its permissions too, and removes what roll made, but leaves what was
/// changed since and says so. A key roll doesn't know changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roll_connect_sets_up_the_tools_it_finds_and_undoes_it() {
    use axum::http::HeaderMap;
    // A key as the gateway makes them (260 random bits and a checksum).
    let key = roll_auth::credentials::new_secret("rgk_");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (k, b) = (key.clone(), base.clone());
    let authorized = move |h: &HeaderMap| h.get("authorization").and_then(|v| v.to_str().ok()) == Some(format!("Bearer {k}").as_str());
    let a2 = authorized.clone();
    let app = axum::Router::new()
        .route(
            "/v1/connect",
            axum::routing::get(move |h: HeaderMap| {
                let (ok, b) = (authorized(&h), b.clone());
                async move { if ok { axum::Json(json!({ "url": b, "name": "Ada's laptop" })).into_response() } else { axum::http::StatusCode::UNAUTHORIZED.into_response() } }
            }),
        )
        .route(
            "/v1/models",
            axum::routing::get(move |h: HeaderMap| {
                let ok = a2(&h);
                async move { axum::Json(if ok { json!({ "data": [{ "id": "claude-sonnet-4-5" }, { "id": "gpt-5" }] }) } else { json!({}) }) }
            }),
        );
    use axum::response::IntoResponse;
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    for d in [".claude", ".codex", ".config/opencode"] {
        std::fs::create_dir_all(h.join(d)).unwrap();
    }
    let settings = "{\n  \"env\": {\n    \"FOO\": \"1\"\n  },\n  \"model\": \"opus\"\n}\n";
    std::fs::create_dir_all(h.join("dotfiles")).unwrap();
    let codex = "model = \"o5\"\nmodel_provider = \"openai\"\n\n[mcp_servers.x]\nurl = \"https://x.example\"\n";
    let zshrc = "export A=1\n";
    std::fs::write(h.join("dotfiles/claude.json"), settings).unwrap();
    std::fs::set_permissions(h.join("dotfiles/claude.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(h.join("dotfiles/claude.json"), h.join(".claude/settings.json")).unwrap();
    std::fs::write(h.join(".codex/config.toml"), codex).unwrap();
    std::fs::write(h.join(".zshrc"), zshrc).unwrap();
    let roll_with = |args: &[&str], stdin: &str| {
        use std::io::Write as _;
        let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(args).env_clear().env("HOME", h).env("SHELL", "/bin/zsh").env("PATH", "/nonexistent").env("ROLL_GATEWAY_URL", &base);
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let roll = |args: &[&str]| roll_with(args, "");
    let connect = |key: &str| roll_with(&["connect"], &format!("{key}\n"));

    // The key is never an argument; one roll doesn't know changes nothing.
    assert!(!roll(&["connect", &key]).status.success());
    let other = roll_auth::credentials::new_secret("rgk_");
    let out = connect(&other);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("doesn't know this key"), "{out:?}");
    assert_eq!(std::fs::read_to_string(h.join(".claude/settings.json")).unwrap(), settings);
    assert!(!connect("rgk_not-a-key").status.success());

    let out = connect(&key);
    let printed = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{printed}");
    assert!(!printed.contains(&key), "the key was printed: {printed}");
    assert!(printed.contains("Claude Code") && printed.contains("Codex") && printed.contains("opencode"), "{printed}");

    let s: Value = serde_json::from_str(&std::fs::read_to_string(h.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!((s["env"]["ANTHROPIC_BASE_URL"].as_str(), s["env"]["ANTHROPIC_AUTH_TOKEN"].as_str(), s["env"]["FOO"].as_str(), s["model"].as_str()), (Some(base.as_str()), Some(key.as_str()), Some("1"), Some("opus")));
    let mode = |p: &str| std::fs::metadata(h.join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(".claude/settings.json"), 0o600);
    assert!(std::fs::symlink_metadata(h.join(".claude/settings.json")).unwrap().file_type().is_symlink(), "still a link");
    assert_eq!(std::fs::read_to_string(h.join(".roll/connect-backups/.claude%settings.json")).unwrap(), settings, "backed up first");
    let c: toml::Table = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap().parse().unwrap();
    assert_eq!((c["model_provider"].as_str(), c["model"].as_str(), c["mcp_servers"]["x"]["url"].as_str()), (Some("roll"), Some("o5"), Some("https://x.example")));
    let p = &c["model_providers"]["roll"];
    assert_eq!((p["base_url"].as_str(), p["env_key"].as_str(), p["wire_api"].as_str()), (Some(format!("{base}/v1").as_str()), Some("ROLL_GATEWAY_KEY"), Some("responses")));
    assert!(!std::fs::read_to_string(h.join(".codex/config.toml")).unwrap().contains(&key));
    let o: Value = serde_json::from_str(&std::fs::read_to_string(h.join(".config/opencode/opencode.json")).unwrap()).unwrap();
    assert_eq!(o["provider"]["roll"]["options"]["apiKey"], "{env:ROLL_GATEWAY_KEY}");
    assert_eq!(o["provider"]["roll"]["models"].as_object().unwrap().keys().collect::<Vec<_>>(), ["claude-sonnet-4-5"]);
    assert_eq!(std::fs::read_to_string(h.join(".roll/gateway.env")).unwrap(), format!("ROLL_GATEWAY_KEY={key}\n"));
    assert_eq!((mode(".roll/gateway.env"), mode(".roll/connect-undo.json")), (0o600, 0o600));
    let rc = std::fs::read_to_string(h.join(".zshrc")).unwrap();
    assert!(rc.starts_with(zshrc) && rc.contains(".roll/gateway.env"), "{rc}");

    // Connecting again starts from the files as they were, and undo puts them back but for what the
    // person changed since: that stays, and undo says so.
    assert!(connect(&key).status.success());
    assert_eq!(std::fs::read_to_string(h.join(".zshrc")).unwrap().matches("roll connect >>>").count(), 1);
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(h.join(".claude/settings.json")).unwrap()).unwrap();
    s["env"]["ANTHROPIC_BASE_URL"] = json!("https://my-proxy.example");
    std::fs::write(h.join(".claude/settings.json"), serde_json::to_string_pretty(&s).unwrap()).unwrap();
    let out = roll(&["connect", "--undo"]);
    let said = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{out:?}");
    assert!(said.contains("Left as it is") && said.contains("env.ANTHROPIC_BASE_URL"), "{said}");
    let s: Value = serde_json::from_str(&std::fs::read_to_string(h.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(s, json!({ "env": { "FOO": "1", "ANTHROPIC_BASE_URL": "https://my-proxy.example" }, "model": "opus" }), "the key went, the person's address stayed");
    assert!(std::fs::symlink_metadata(h.join(".claude/settings.json")).unwrap().file_type().is_symlink());
    assert_eq!(mode(".claude/settings.json"), 0o644);
    assert_eq!(std::fs::read_to_string(h.join(".codex/config.toml")).unwrap(), codex);
    assert_eq!(std::fs::read_to_string(h.join(".zshrc")).unwrap(), zshrc);
    for gone in [".config/opencode/opencode.json", ".roll/gateway.env", ".roll/connect-undo.json"] {
        assert!(!h.join(gone).exists(), "{gone}");
    }
    assert!(String::from_utf8_lossy(&roll(&["connect", "--undo"]).stdout).contains("changed nothing"));
}

/// A bot follows a playbook end to end (docs/code/bots.md §7.8, "Playbooks"): asked to deploy a
/// repo with Postgres and Redis, its turn reads `ship_from_github` from its `platform` server and
/// makes the project, the databases, the service linked to both (roll writes the connection
/// strings into it from the links), links again and redeploys, each step done or a card waiting on
/// the person, and reports. It needs a rolld with every product on (`pnpm dev:rolld`), named by
/// `ROLL_JOURNEY_API` with its operator token in `ROLL_JOURNEY_TOKEN`: this file's relay is roll
/// code's alone. Postgres is still being built: `ROLL_JOURNEY_POSTGRES=1` adds its step where that
/// rolld has it working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a bot's turn gets its platform server with feat/bots-platform-reach; then run it against a rolld with every product on (ROLL_JOURNEY_API, ROLL_JOURNEY_TOKEN)"]
async fn a_bot_ships_a_repo_with_postgres_and_redis_by_its_playbook() {
    let api = std::env::var("ROLL_JOURNEY_API").expect("ROLL_JOURNEY_API: a rolld with every product on");
    let token = std::env::var("ROLL_JOURNEY_TOKEN").expect("ROLL_JOURNEY_TOKEN: its operator token");
    let http = reqwest::Client::new();
    let req = |method: &str, path: &str, body: Option<Value>| {
        let mut b = http.request(method.parse().unwrap(), format!("{api}{path}")).bearer_auth(&token);
        if let Some(v) = body {
            b = b.json(&v);
        }
        async move {
            let r = b.send().await.unwrap();
            let s = r.status();
            (s, r.json::<Value>().await.unwrap_or(Value::Null))
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("agent");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("config.toml"), "[providers.codex]\nbinary = \"/nonexistent/codex\"\n\n[providers.claude]\nbinary = \"/nonexistent/claude\"\n").unwrap();
    let owner = format!("journey{}", std::process::id());
    let (s, v) = req("POST", "/v1/code/owners", Some(json!({ "name": owner, "kind": "org" }))).await;
    assert!(s.is_success(), "{v}");
    let cmd = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(args)
            .current_dir(dir.path())
            .env("ROLL_API_URL", &api)
            .env("ROLL_AGENT_CONFIG", dir.path().join("agent.json"))
            .env("ROLL_AGENT_HOME", &data)
            .env("NO_COLOR", "1")
            .env_remove("ROLL_AGENT_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    };
    // The daemon logs in with a code the test approves as the operator.
    let mut login = cmd(&["agent", "login", "--name", "journey"]).spawn().unwrap();
    let printed = lines(&mut login);
    let code = loop {
        let line = printed.recv_timeout(Duration::from_secs(20)).expect("login prints a code");
        if let Some(c) = line.split("confirm the code ").nth(1) {
            break c.trim().to_string();
        }
    };
    let (s, v) = req("POST", &format!("/v1/code/agents/{owner}/login/approve"), Some(json!({ "user_code": code }))).await;
    assert_eq!(s, 204, "{v}");
    assert!(wait_for(&mut login, Duration::from_secs(20)).is_some_and(|s| s.success()));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("agent.json")).unwrap()).unwrap();
    let machine = saved["machine"].as_str().unwrap().to_string();
    let mut up = cmd(&["agent", "up"]);
    up.env("ROLL_AGENT_FAKE", "1");
    let mut daemon = up.spawn().unwrap();
    let log = lines(&mut daemon);
    let bot = json!({ "handle": "shipper", "provider": "echo", "home": { "kind": "machine", "id": machine }, "instructions": "", "credential": "owner_plan" });
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (s, v) = req("POST", &format!("/v1/code/agents/{owner}/bots"), Some(bot.clone())).await;
        if s == 201 {
            break;
        }
        assert!(Instant::now() < deadline, "no bot: {v}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Postgres is still being built: its step runs only where that rolld has it working.
    let postgres = std::env::var("ROLL_JOURNEY_POSTGRES").is_ok_and(|v| v == "1");
    let mut links = vec![json!({ "kind": "redis", "ref": "$r.id" })];
    let mut steps = vec![json!({ "tool": "workspace_create_project", "args": { "name": "shop" }, "as": "p" })];
    if postgres {
        steps.push(json!({ "tool": "postgres_create_project", "args": { "name": "shop", "workspace_project": "$p.id" }, "as": "pg" }));
        links.push(json!({ "kind": "postgres", "ref": "$pg.id" }));
    }
    steps.extend([
        json!({ "tool": "redis_create_database", "args": { "name": "shop", "workspace_project": "$p.id" }, "as": "r" }),
        json!({ "tool": "apps_create_service", "args": { "project": "$p.id", "name": "shop", "source": { "kind": "image", "image": "nginx:alpine" }, "links": links }, "as": "s" }),
        json!({ "tool": "apps_link", "args": { "service": "$s.id", "kind": "redis", "ref": "$r.id" } }),
        json!({ "tool": "apps_redeploy", "args": { "service": "$s.id", "env": "production", "message": "linked" } }),
    ]);
    let steps = Value::Array(steps);
    let chat = format!("/v1/code/agents/{owner}/bots/shipper/chat");
    let (s, v) = req("POST", &chat, Some(json!({ "message": format!("roll:journey ship_from_github {steps}"), "key": "j1" }))).await;
    assert_eq!(s, 201, "{v}");
    let deadline = Instant::now() + Duration::from_secs(180);
    let turn = loop {
        let (_, v) = req("GET", &chat, None).await;
        if matches!(v["turns"][0]["state"].as_str(), Some("done" | "failed")) {
            break v["turns"][0].clone();
        }
        assert!(Instant::now() < deadline, "the turn never ended: {v}\n{}", log.try_iter().collect::<Vec<_>>().join("\n"));
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let summary = turn["report"]["summary"].as_str().unwrap_or_default().to_string();
    assert!(summary.contains("Journey ship_from_github: read its playbook"), "{turn}");
    let tools = ["workspace_create_project", "postgres_create_project", "redis_create_database", "apps_create_service", "apps_link", "apps_redeploy"];
    for tool in tools.into_iter().filter(|t| postgres || !t.starts_with("postgres_")) {
        // Done, or a card the person answers: never refused, never skipped as outside the playbook.
        assert!(summary.lines().any(|l| l.starts_with(&format!("{tool}: done")) || l.starts_with(&format!("{tool}: waiting on you"))), "{tool} in {summary}");
    }
    daemon.kill().unwrap();
    let _ = daemon.wait();
}
