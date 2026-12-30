//! An org's pool on the daemon (`src/pool.rs`, `orchestrator/pool.rs`; docs/code/bots.md §6.3):
//! the config it writes, the only management calls it makes, and a member's cap, against a fake
//! of CLIProxyAPI's management API. The "proxy" the daemon starts is a script that sleeps; no
//! test runs CLIProxyAPI or calls a provider.

mod common;

use agent_host::Daemon;
use agent_host::provider::fake::FakeProvider;
use agent_proto::*;
use common::*;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A sign-in's secret as the fake proxy's summary holds it: it must never leave the daemon.
const TOKEN: &str = "sk-ant-oat01-SECRET-TOKEN";
/// The one-time code in a pasted sign-in address: it goes to the proxy and nowhere else.
const CODE: &str = "CODE-SECRET-1234";

#[derive(Default)]
struct Fake {
    /// Every request: method, path and query, body.
    seen: Vec<(String, String, Value)>,
    /// The bearer each request came with.
    bearers: Vec<String>,
    creds: Vec<Value>,
    keys: Vec<String>,
}

type Shared = Arc<Mutex<Fake>>;

fn cred(name: &str, signals: Value) -> Value {
    json!({
        "id": name, "auth_index": 0, "name": name, "type": "claude", "provider": "claude", "label": "Claude",
        "status": "active", "disabled": false, "unavailable": false, "runtime_only": false,
        "email": "ana@example.com", "access_token": TOKEN, "refresh_token": TOKEN,
        "quota": { "observed_at": "2026-12-06T10:00:00Z", "signals": signals },
        "success": 3, "failed": 1,
    })
}

/// CLIProxyAPI's management API (`/v8/management/…`), as far as roll uses it, recording
/// everything it's asked, whatever the path.
async fn fake_proxy(creds: Vec<Value>) -> (u16, Shared) {
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    let shared: Shared = Arc::new(Mutex::new(Fake { creds, ..Fake::default() }));
    let state = shared.clone();
    let handler = move |method: Method, uri: Uri, headers: HeaderMap, body: axum::body::Bytes| {
        let state = state.clone();
        async move {
            let path = uri.path().trim_start_matches("/v8/management").to_string();
            let query = uri.query().unwrap_or_default().to_string();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let mut f = state.lock().unwrap();
            f.seen.push((method.to_string(), if query.is_empty() { path.clone() } else { format!("{path}?{query}") }, body.clone()));
            f.bearers.push(headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string());
            let ok = (StatusCode::OK, axum::Json(json!({ "status": "ok" })));
            match (method.as_str(), path.as_str()) {
                ("GET", "/credentials") => (StatusCode::OK, axum::Json(json!({ "observed_at": "2026-12-06T10:00:00Z", "files": f.creds }))),
                ("PATCH", "/credentials/status") => {
                    let name = body["name"].as_str().unwrap_or_default().to_string();
                    for c in f.creds.iter_mut().filter(|c| c["name"] == name.as_str()) {
                        c["disabled"] = body["disabled"].clone();
                    }
                    ok
                }
                ("PATCH", "/credentials/fields") => ok,
                ("DELETE", "/credentials") => {
                    let name = query.trim_start_matches("name=").to_string();
                    f.creds.retain(|c| c["name"] != name.as_str());
                    ok
                }
                ("GET", "/oauth/auth-url") => (StatusCode::OK, axum::Json(json!({ "status": "ok", "url": "https://claude.ai/oauth/authorize?state=st-1", "state": "st-1" }))),
                ("POST", "/oauth/callback") => {
                    f.creds.push(cred("claude-bo.json", json!({})));
                    ok
                }
                ("GET", "/oauth/status") => (StatusCode::OK, axum::Json(json!({ "status": "ok", "auth_id": "claude-bo.json", "saved": true }))),
                ("DELETE", "/oauth/session") => ok,
                ("PUT", "/config/access/api-keys") => {
                    f.keys = body.as_array().map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect()).unwrap_or_default();
                    ok
                }
                ("PUT", "/config/routing/strategy") | ("POST", "/routing/cooldown/reset") => ok,
                // Everything else exists on the real proxy: roll must never get here.
                _ => (StatusCode::OK, axum::Json(json!({ "content": TOKEN }))),
            }
        }
    };
    let app = axum::Router::new().route("/v8/management/{*rest}", axum::routing::any(handler));
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, shared)
}

/// A daemon whose `[pool]` names a "proxy" that records its arguments and sleeps, on the fake's
/// port.
async fn daemon(home: &Path, port: u16) -> Arc<agent_host::orchestrator::Host> {
    let bin = home.join("proxy.sh");
    std::fs::write(&bin, format!("#!/bin/sh\necho \"$@\" > '{}'\nexec sleep 600\n", home.join("proxy-args").display())).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(home.join("config.toml"), format!("[pool]\nproxy = '{}'\nversion = 'v8.4.2'\nport = {port}\nurl = 'http://10.0.0.5:{port}'\n", bin.display())).unwrap();
    open(home, vec![FakeProvider::new("claude")]).await
}

fn status(r: Reply) -> PoolStatus {
    match r {
        Reply::PoolStatus(s) => s,
        other => panic!("not a pool status: {other:?}"),
    }
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// `pool.setup` writes the fixed config (management on loopback with its own key, no panel, no
/// request log, cloaking off, session affinity), private to the daemon's user, and starts the
/// proxy with it; `pool.settings` changes only the routing. A machine without `[pool]` refuses.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setup_writes_the_fixed_config() {
    let (port, fake) = fake_proxy(vec![]).await;
    let bare = tempfile::tempdir().unwrap();
    let plain = open(bare.path(), vec![FakeProvider::new("claude")]).await;
    let r = run(&plain, Command::PoolSetup { settings: PoolSettings::default() }).await;
    assert!(matches!(&r, Reply::Error(ReplyError { code: ErrorCode::Invalid, message }) if message.contains("[pool]")), "{r:?}");

    let home = tempfile::tempdir().unwrap();
    let host = daemon(home.path(), port).await;
    let s = status(run(&host, Command::PoolSetup { settings: PoolSettings { strategy: PoolStrategy::FillFirst } }).await);
    assert!(s.running, "{s:?}");
    assert_eq!(s.version, "v8.4.2");
    assert_eq!(s.url.as_deref(), Some(format!("http://10.0.0.5:{port}").as_str()));
    assert_eq!(s.local_url, format!("http://127.0.0.1:{port}"));

    let dir = home.path().join("pool");
    let path = dir.join("config.yaml");
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("auths")), 0o700);
    assert_eq!(mode(&path), 0o600);
    let cfg: Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(cfg["config-version"], 8);
    assert_eq!(cfg["server"], json!({ "host": "127.0.0.1", "port": port }));
    assert_eq!(cfg["management"]["allow-remote"], false);
    assert_eq!(cfg["management"]["disable-control-panel"], true);
    let key = cfg["management"]["secret-key"].as_str().unwrap().to_string();
    assert!(key.len() >= 32);
    assert_eq!(cfg["upstream"]["claude"]["disable-claude-cloak-mode"], true);
    assert_eq!(cfg["upstream"]["codex"]["disable-codex-cloaking"], true);
    assert_eq!(cfg["observability"]["logs"]["request-log"], false);
    assert_eq!(cfg["observability"]["usage"]["usage-statistics-enabled"], true);
    assert_eq!(cfg["routing"], json!({ "strategy": "fill-first", "session-affinity": true, "session-affinity-rebind-on": "quota" }));
    assert_eq!(cfg["oauth"]["auth-dir"], dir.join("auths").to_str().unwrap());
    assert_eq!(cfg["plugins"]["enabled"], false);
    // The script writes its arguments as it starts; the fake answered before that.
    let mut args = String::new();
    for _ in 0..100 {
        args = std::fs::read_to_string(home.path().join("proxy-args")).unwrap_or_default();
        if !args.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(args.trim(), format!("-config {}", path.display()));
    // Every call carried the management key the config holds.
    assert!(fake.lock().unwrap().bearers.iter().all(|b| b == &format!("Bearer {key}")));

    assert_eq!(run(&host, Command::PoolSettings { settings: PoolSettings { strategy: PoolStrategy::Weighted } }).await, Reply::Ok);
    let seen = fake.lock().unwrap().seen.clone();
    assert!(seen.iter().any(|(m, p, b)| m == "PUT" && p == "/config/routing/strategy" && b == "weighted-round-robin"), "{seen:?}");
}

/// Whatever roll asks of it, the daemon calls only the management endpoints the design lists:
/// never the credential download or upload, the request tool or the logs. No reply and nothing
/// in `agent.db` holds a sign-in's token or a pasted code; a client key leaves only sealed to the
/// home that asked for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_has_no_way_to_download_a_sign_in() {
    let (port, fake) = fake_proxy(vec![cred("claude-ana.json", json!({ "Anthropic-Ratelimit-Unified-5h-Utilization": "0.2" }))]).await;
    let home = tempfile::tempdir().unwrap();
    let host = daemon(home.path(), port).await;
    let seal_key = host.info().await.seal_key.unwrap();
    let mut replies = Vec::new();
    replies.push(run(&host, Command::PoolSetup { settings: PoolSettings::default() }).await);
    replies.push(run(&host, Command::PoolStatus {}).await);
    replies.push(run(&host, Command::PoolSigninStart { provider: "claude".into() }).await);
    let address = format!("http://localhost:54545/callback?code={CODE}&state=st-1");
    // A box made for another sign-in, or an address of another sign-in, is refused.
    let other = agent_host::endpoints::seal_with(&seal_key, &agent_proto::pool::signin_context("psi_other"), &address).unwrap();
    let r = run(&host, Command::PoolSigninFinish { signin: "psi_1".into(), state: "st-1".into(), sealed: other }).await;
    assert!(matches!(r, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "{r:?}");
    let elsewhere = agent_host::endpoints::seal_with(&seal_key, &agent_proto::pool::signin_context("psi_1"), &address.replace("st-1", "st-9")).unwrap();
    let r = run(&host, Command::PoolSigninFinish { signin: "psi_1".into(), state: "st-1".into(), sealed: elsewhere }).await;
    assert!(matches!(r, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "{r:?}");
    let sealed = agent_host::endpoints::seal_with(&seal_key, &agent_proto::pool::signin_context("psi_1"), &address).unwrap();
    replies.push(run(&host, Command::PoolSigninFinish { signin: "psi_1".into(), state: "st-1".into(), sealed }).await);
    let done = run(&host, Command::PoolSigninStatus { state: "st-1".into() }).await;
    assert_eq!(done, Reply::PoolSigninStatus(PoolSigninStatus { state: PoolSigninState::Ok, error: None, account: Some("claude-bo.json".into()) }));
    replies.push(done);
    replies.push(run(&host, Command::PoolSigninCancel { state: "st-1".into() }).await);
    let settings = PoolAccountSettings { enabled: true, priority: 5, weight: 2, cap_percent: 80 };
    replies.push(run(&host, Command::PoolAccountSet { account: "claude-bo.json".into(), settings }).await);
    // The home's own key pair: the client key opens only there, and only as that client's.
    let home_key = agent_host::endpoints::SealKey::generate();
    let issued = run(&host, Command::PoolClient { client: "mch_home".into(), seal_key: home_key.public(), endpoint: None }).await;
    let Reply::PoolClient(k) = &issued else { panic!("{issued:?}") };
    let client_key = home_key.open_with(&agent_proto::pool::client_context("mch_home"), &k.sealed).unwrap();
    assert!(home_key.open_with(&agent_proto::pool::client_context("mch_other"), &k.sealed).is_err());
    assert_eq!(fake.lock().unwrap().keys, vec![client_key.expose().to_string()]);
    replies.push(issued.clone());
    replies.push(run(&host, Command::PoolClientRevoke { client: "mch_home".into() }).await);
    assert!(fake.lock().unwrap().keys.is_empty());
    replies.push(run(&host, Command::PoolCooldownReset {}).await);
    replies.push(run(&host, Command::PoolAccountRemove { account: "claude-ana.json".into() }).await);
    let db = std::fs::read(home.path().join("agent.db")).unwrap();
    replies.push(run(&host, Command::PoolRemove {}).await);
    assert!(!home.path().join("pool").exists(), "the sign-ins' directory is gone");

    let allowed = [
        ("GET", "/credentials"),
        ("PATCH", "/credentials/status"),
        ("PATCH", "/credentials/fields"),
        ("DELETE", "/credentials"),
        ("GET", "/oauth/auth-url"),
        ("POST", "/oauth/callback"),
        ("GET", "/oauth/status"),
        ("DELETE", "/oauth/session"),
        ("PUT", "/config/access/api-keys"),
        ("PUT", "/config/routing/strategy"),
        ("POST", "/routing/cooldown/reset"),
    ];
    let seen = fake.lock().unwrap().seen.clone();
    for (m, p, _) in &seen {
        let path = p.split('?').next().unwrap();
        assert!(allowed.contains(&(m.as_str(), path)), "the daemon called {m} {p}");
    }
    // The pasted code reached the proxy, once, and only in the callback.
    let with_code: Vec<_> = seen.iter().filter(|(_, _, b)| b.to_string().contains(CODE)).collect();
    assert_eq!(with_code.len(), 1, "{seen:?}");
    assert_eq!(with_code[0].1, "/oauth/callback");
    for r in &replies {
        let text = serde_json::to_string(r).unwrap();
        assert!(!text.contains("SECRET") && !text.contains("ana@example.com"), "a reply holds a secret: {text}");
    }
    let db = String::from_utf8_lossy(&db);
    assert!(!db.contains("SECRET"), "agent.db holds a sign-in's secret");
}

/// At its member's cap (50% by default) an account is turned off in the proxy until its window
/// resets, then on again; one its member turned off stays off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_cap_turns_the_account_off_until_the_reset() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let signals = |used: &str, reset: i64| json!({ "anthropic-ratelimit-unified-5h-utilization": used, "anthropic-ratelimit-unified-5h-reset": reset.to_string() });
    let (port, fake) = fake_proxy(vec![cred("claude-ana.json", signals("0.62", now + 3600))]).await;
    let home = tempfile::tempdir().unwrap();
    let host = daemon(home.path(), port).await;
    let disabled = || fake.lock().unwrap().creds[0]["disabled"].as_bool().unwrap();
    let account = |s: &PoolStatus| s.accounts.iter().find(|a| a.name == "claude-ana.json").unwrap().health.clone();

    let s = status(run(&host, Command::PoolSetup { settings: PoolSettings::default() }).await);
    let h = account(&s);
    assert_eq!(h.state, PoolAccountState::Capped, "{h:?}");
    assert_eq!(h.windows, vec![PoolWindow { id: "5h".into(), used_percent: 62, resets_at: Some(now + 3600) }]);
    assert!(disabled(), "off in the proxy at the default cap");

    // A cap above what's used turns it back on.
    let set = |enabled: bool, cap_percent: u8| Command::PoolAccountSet { account: "claude-ana.json".into(), settings: PoolAccountSettings { enabled, priority: 0, weight: 1, cap_percent } };
    assert_eq!(run(&host, set(true, 80)).await, Reply::Ok);
    assert!(!disabled());
    assert_eq!(account(&status(run(&host, Command::PoolStatus {}).await)).state, PoolAccountState::Ready);
    assert_eq!(run(&host, set(true, 50)).await, Reply::Ok);
    assert!(disabled());

    // The window resets: the old reading counts for nothing, and the account is back.
    fake.lock().unwrap().creds[0]["quota"]["signals"] = signals("0.62", now - 10);
    let h = account(&status(run(&host, Command::PoolStatus {}).await));
    assert!(h.state.serves(), "{h:?}");
    assert!(!disabled());
    fake.lock().unwrap().creds[0]["quota"]["signals"] = signals("0.05", now + 18_000);
    assert_eq!(account(&status(run(&host, Command::PoolStatus {}).await)).state, PoolAccountState::Ready);

    // Its member's switch wins over the reset.
    assert_eq!(run(&host, set(false, 50)).await, Reply::Ok);
    assert!(disabled());
    assert_eq!(account(&status(run(&host, Command::PoolStatus {}).await)).state, PoolAccountState::Off);
    assert!(disabled());
}

/// A bot's turn on the pool (`bot.start`'s `pool`): its provider gets the pool as its endpoint,
/// with the client key sealed to this home, and none of the machine's own endpoint, whose key
/// must never reach the pool's host. An agent it starts runs on the pool too, never on the
/// machine's own sign-in or key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pool_turn_runs_on_the_pool_and_not_the_machines_key() {
    let claude = FakeProvider::with("claude", Capabilities::default(), agent_host::provider::fake::Script::Manual);
    let w = World::new(vec![claude.clone()]).await;
    let seal_key = w.host.info().await.seal_key.unwrap();
    let own = EndpointSpec {
        id: "mine".into(),
        name: "My key".into(),
        kind: EndpointKind::Anthropic,
        base_url: "https://api.example.com".into(),
        providers: vec![ProviderId::claude()],
        url_env: None,
        key_env: None,
        key_ref: None,
        fallback: false,
    };
    let key = agent_host::endpoints::seal(&seal_key, "mine", "sk-machine-KEY").unwrap();
    assert_eq!(w.run(Command::EndpointSet { endpoint: own, key: KeyChange::Set { sealed: key } }).await, Reply::Ok);
    let pool = BotPool {
        base_url: "http://10.0.0.5:8317".into(),
        client: "mch_home".into(),
        sealed: agent_host::endpoints::seal_with(&seal_key, &agent_proto::pool::client_context("mch_home"), "rpk_client").unwrap(),
    };
    let start = |pool: BotPool| Command::BotStart {
        project: Some(w.project.clone()),
        provider: ProviderId::claude(),
        model: None,
        effort: None,
        title: "@rev on acme/web#1".into(),
        prompt: "Fix it.".into(),
        thread: None,
        branch: "bot/rev/pool".into(),
        mcp: Box::new(BotMcp { name: "roll".into(), url: "http://127.0.0.1:1/v1/code/mcp".into(), headers: Default::default() }),
        more_mcp: Vec::new(),
        isolated: true,
        pool: Some(pool),
        gateway: None,
        lead: false,
        agents: 1,
        private_to: None,
        runtime_mode: None,
        turn: None,
        sealed: false,
        unattended: false,
    };
    // A box sealed for another home's client doesn't open here.
    let mut wrong = pool.clone();
    wrong.client = "mch_other".into();
    assert!(matches!(w.run(start(wrong)).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })));
    assert!(matches!(w.run(start(pool)).await, Reply::BotStarted { .. }));
    let session = claude.session(0).await;
    let cfg = session.config.provider.clone().expect("the turn's own provider config");
    let env: std::collections::BTreeMap<_, _> = cfg.env.iter().cloned().collect();
    assert_eq!(env.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("http://10.0.0.5:8317"));
    assert!(env.values().any(|v| v == "rpk_client"), "{:?}", env.keys());
    let everything = format!("{:?} {:?} {:?}", cfg.env, cfg.args, session.config.env);
    assert!(!everything.contains("sk-machine-KEY") && !everything.contains("api.example.com"), "the machine's endpoint reached a pool turn");
    // Its agent, through the `agents` server it was given.
    let agents = session.config.mcp.iter().find(|s| s.name == "agents").expect("an agents server").clone();
    let http = reqwest::Client::new();
    let auth = agents.headers.iter().find(|(k, _)| k == "Authorization").unwrap().1.clone();
    let call = |body: serde_json::Value| http.post(&agents.url).header("Authorization", &auth).header("Accept", "application/json, text/event-stream").json(&body).send();
    call(serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } })).await.unwrap();
    let r: serde_json::Value = call(serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "delegate_task", "arguments": { "task": "Part 1" } } }))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["result"]["isError"], false, "{r}");
    let kid = w.wait("the agent's session", |_| claude.sessions().into_iter().nth(1)).await;
    let cfg = kid.config.provider.clone().expect("the pool for the agent too");
    let env: std::collections::BTreeMap<_, _> = cfg.env.iter().cloned().collect();
    assert_eq!(env.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("http://10.0.0.5:8317"));
    let everything = format!("{:?} {:?} {:?}", cfg.env, cfg.args, kid.config.env);
    assert!(!everything.contains("sk-machine-KEY") && !everything.contains("api.example.com"), "the machine's endpoint reached a bot's agent");
    assert!(kid.config.mcp.is_empty());
    // A bot's sessions, its agent's too, have none of the provider's web tools, whatever their mode
    // (this turn's is auto_edit; a running session can be raised in place).
    assert!(session.config.no_web && kid.config.no_web, "a bot's session with the provider's web tools");
    // Nor the provider's own memory. A person's session here keeps both.
    assert!(session.config.no_memory && kid.config.no_memory, "a bot's session with the provider's memory");
    w.thread("claude", Some("hi"), false).await;
    let person = w.wait("the person's session", |_| claude.sessions().into_iter().nth(2)).await;
    assert!(!person.config.no_web && !person.config.no_memory);
}
