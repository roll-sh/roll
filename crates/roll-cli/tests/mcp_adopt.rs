//! `roll mcp adopt`, `roll mcp policy export` (docs/mcp.md, "Adopting other servers") and the
//! connect paths writing search mode: the
//! real binary, a home of clients' files, and the MCP gateway's routes behind rolld's gate in
//! process, with a fake upstream on loopback (one URL with OAuth metadata, one without).

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const OPERATOR: &str = "operator-token-0123456789abcdef-0123";
/// The tracker's key in the client's file: never printed, sent only once confirmed.
const KEY: &str = "trk_live_0123456789abcdefWXYZ";
const GITHUB_PAT: &str = "ghp_0123456789abcdefghijABCD";

struct TestSeal;

impl roll_mcp::gateway::Seal for TestSeal {
    fn seal(&self, id: &str, value: &str) -> Result<String, String> {
        Ok(format!("{id}|{}", value.chars().rev().collect::<String>()))
    }
    fn open(&self, id: &str, sealed: &str) -> Result<String, String> {
        Ok(sealed.strip_prefix(&format!("{id}|")).ok_or("sealed for another upstream")?.chars().rev().collect())
    }
}

/// Every `X-Api-Key` the fake upstream got.
type Keys = Arc<Mutex<Vec<String>>>;

async fn mcp(State(keys): State<Keys>, headers: HeaderMap, axum::Json(msg): axum::Json<Value>) -> axum::response::Response {
    keys.lock().unwrap().push(headers.get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string());
    let result = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => json!({ "protocolVersion": "2025-11-25", "capabilities": { "tools": {} }, "serverInfo": { "name": "tracker", "version": "1" } }),
        _ if msg.get("id").is_none() => return StatusCode::ACCEPTED.into_response(),
        "tools/list" => json!({ "tools": [{ "name": "search", "description": "Search issues", "inputSchema": { "type": "object" }, "annotations": { "readOnlyHint": true } }] }),
        _ => json!({}),
    };
    axum::Json(json!({ "jsonrpc": "2.0", "id": msg["id"], "result": result })).into_response()
}

/// The fake upstream (`/mcp` takes a key; `/docs` is OAuth-protected, its metadata at the
/// well-known address), and the gateway's routes behind the gate.
async fn serve() -> (String, String, Keys, tempfile::TempDir) {
    let keys: Keys = Default::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    let metadata = json!({ "resource": format!("{upstream}/docs"), "authorization_servers": [format!("{upstream}/auth")] });
    let app = axum::Router::new()
        .route("/mcp", axum::routing::post(mcp))
        .route("/.well-known/oauth-protected-resource/docs", axum::routing::get(move || async move { axum::Json(metadata) }))
        .with_state(keys.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let config = roll_access::Config { locked: true, api_url: api.clone(), ..Default::default() };
    let access = roll_access::Access::open(&code_sql::Target::Sqlite(dir.path().join("access.db")), Default::default(), config, Default::default()).unwrap();
    let gate = roll_auth::Gate::new(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), Vec::new());
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())));
    let settings = roll_mcp::gateway::Settings { allow_private: true, seal: Some(Arc::new(TestSeal)), secrets: None, locked: true, live_for: std::time::Duration::ZERO, api_url: api.clone(), web_url: api.clone(), origins: Vec::new(), stdio: None };
    let gateway = roll_mcp::gateway::Gateway::new(access.clone(), settings).unwrap();
    let router = roll_access::api::router(access).merge(roll_mcp::gateway::routes(gateway)).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (api, upstream, keys, dir)
}

/// `roll <args>` as the operator, at home in `home`, with no terminal.
fn roll(api: &str, home: &Path, args: &[&str]) -> Output {
    roll_on(api, home, "", args)
}

/// `roll` with `path` as its PATH (a fake client's CLI).
fn roll_on(api: &str, home: &Path, path: &str, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
    c.env_clear().env("PATH", path).env("HOME", home).env("ROLL_API_URL", api).env("ROLL_ADMIN_TOKEN", OPERATOR);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c.output().unwrap()
}

/// What a command that worked printed (both streams), checked for a credential in the clear.
fn out(o: &Output) -> String {
    let all = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "{all}");
    assert!(!all.contains(KEY) && !all.contains(GITHUB_PAT), "a credential printed: {all}");
    all
}

fn upstreams(api: &str, home: &Path) -> Value {
    serde_json::from_slice(&roll(api, home, &["--json", "mcp", "upstream", "list"]).stdout).unwrap()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A dry run lists each server as what it would become (oauth, shared, a stdio package on roll
/// apps, or why not), shows credentials masked, and registers and changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_lists_what_each_server_would_become_and_changes_nothing() {
    let (api, upstream, keys, _dir) = serve().await;
    let home = tempfile::tempdir().unwrap();
    let cursor = home.path().join(".cursor/mcp.json");
    let servers = json!({ "mcpServers": {
        "docs": { "url": format!("{upstream}/docs") },
        "tracker": { "url": format!("{upstream}/mcp"), "headers": { "X-Api-Key": KEY } },
        "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github@2025.4.8"], "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": GITHUB_PAT } },
        "latest": { "command": "npx", "args": ["-y", "some-mcp@latest"] },
        "local": { "command": "node", "args": ["server.js"] },
    } });
    write(&cursor, &serde_json::to_string_pretty(&servers).unwrap());
    let before = std::fs::read_to_string(&cursor).unwrap();

    let listed: Value = serde_json::from_str(&out(&roll(&api, home.path(), &["--json", "mcp", "adopt", "--client", "cursor", "--project", "prj_x"]))).unwrap();
    let kind = |server: &str| listed.as_array().unwrap().iter().find(|p| p["server"] == server).map(|p| (p["kind"].as_str().unwrap().to_string(), p["detail"].clone(), p["credential"].clone())).unwrap();
    assert_eq!(kind("docs"), ("oauth".into(), json!({ "url": format!("{upstream}/docs") }), Value::Null));
    assert_eq!(kind("tracker"), ("shared".into(), json!({ "url": format!("{upstream}/mcp") }), json!("X-Api-Key: trk_…WXYZ")));
    assert_eq!(kind("github"), ("stdio".into(), json!({ "package": "npm:@modelcontextprotocol/server-github@2025.4.8", "args": [] }), json!("GITHUB_PERSONAL_ACCESS_TOKEN=ghp_…ABCD")));
    let (k, why, _) = kind("latest");
    assert!(k == "none" && why["reason"].as_str().unwrap().contains("isn't an exact version"), "{why}");
    let (k, why, _) = kind("local");
    assert!(k == "none" && why["reason"].as_str().unwrap().contains("node isn't a package"), "{why}");

    // Without a terminal and without --yes it's a dry run, said in words.
    let said = out(&roll(&api, home.path(), &["mcp", "adopt", "--client", "cursor", "--project", "prj_x"]));
    assert!(said.contains("shared upstream tracker") && said.contains("trk_…WXYZ") && said.contains("dry run (no terminal to confirm on: pass --yes)"), "{said}");
    assert_eq!(std::fs::read_to_string(&cursor).unwrap(), before);
    assert!(!home.path().join(".cursor/mcp.json.roll-backup").exists());
    assert_eq!(upstreams(&api, home.path()), json!([]));
    assert!(!keys.lock().unwrap().iter().any(|k| k == KEY), "the dry run sent the key");
}

/// A confirmed adoption: a credential is held back until that one is confirmed, then sent in the
/// request; the upstream is registered once for both clients that had it, and each file is
/// rewritten to roll's server with a copy of it as it was beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_adoption_registers_the_server_and_rewrites_the_files() {
    let (api, upstream, keys, _dir) = serve().await;
    let home = tempfile::tempdir().unwrap();
    let cursor = home.path().join(".cursor/mcp.json");
    write(&cursor, &serde_json::to_string_pretty(&json!({ "mcpServers": { "tracker": { "url": format!("{upstream}/mcp"), "headers": { "X-Api-Key": KEY } }, "local": { "command": "node", "args": ["server.js"] } }, "keep": 1 })).unwrap());
    let codex = home.path().join(".codex/config.toml");
    let codex_was = format!("model = \"o5\"\n\n[mcp_servers.tracker]\nurl = \"{upstream}/mcp\"\n\n[mcp_servers.tracker.http_headers]\n\"X-Api-Key\" = \"{KEY}\"\n\n# mine\n[profiles.fast]\nmodel = \"o5-mini\"\n");
    write(&codex, &codex_was);
    let cursor_was = std::fs::read_to_string(&cursor).unwrap();
    let adopt = ["mcp", "adopt", "--client", "cursor", "--client", "codex", "--yes"];

    // --yes alone never moves a credential: the server is skipped, nothing sent or changed.
    let said = out(&roll(&api, home.path(), &adopt));
    assert!(said.contains("skipped Cursor tracker: its credential (X-Api-Key: trk_…WXYZ) stays") && said.contains("--move-credential tracker"), "{said}");
    assert_eq!(upstreams(&api, home.path()), json!([]));
    assert_eq!(std::fs::read_to_string(&cursor).unwrap(), cursor_was);

    // Confirmed: registered (unreviewed, its credential sealed), once for both clients.
    let mut args = adopt.to_vec();
    args.extend(["--move-credential", "tracker"]);
    let said = out(&roll(&api, home.path(), &args));
    assert!(said.contains("registered Cursor tracker as tracker") && said.contains("Codex tracker is tracker registered above"), "{said}");
    let list = upstreams(&api, home.path());
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!((list[0]["name"].as_str(), list[0]["auth"].as_str(), list[0]["origin"].as_str()), (Some("tracker"), Some("shared"), Some(upstream.as_str())), "{list}");
    assert!(list[0]["reviewed_at"].is_null(), "{list}");
    // The key reached the upstream through roll.
    out(&roll(&api, home.path(), &["mcp", "upstream", "show", "tracker"]));
    assert_eq!(keys.lock().unwrap().last().map(String::as_str), Some(KEY));

    // Each file: roll's server instead of the tracker, the rest as it was, and a copy beside it.
    let now: Value = serde_json::from_str(&std::fs::read_to_string(&cursor).unwrap()).unwrap();
    assert_eq!(now["mcpServers"]["roll"]["url"], json!(format!("{api}/v1/mcp?tools=search")), "{now}");
    assert!(now["mcpServers"].get("tracker").is_none() && now["mcpServers"]["local"]["command"] == "node" && now["keep"] == 1, "{now}");
    assert_eq!(std::fs::read_to_string(home.path().join(".cursor/mcp.json.roll-backup")).unwrap(), cursor_was);
    let text = std::fs::read_to_string(&codex).unwrap();
    assert!(!text.contains("tracker") && !text.contains(KEY) && text.contains("# mine\n[profiles.fast]\nmodel = \"o5-mini\"") && text.starts_with("model = \"o5\""), "{text}");
    let parsed: toml::Table = text.parse().unwrap();
    assert_eq!(parsed["mcp_servers"]["roll"]["url"].as_str(), Some(format!("{api}/v1/mcp?tools=search").as_str()));
    assert_eq!(std::fs::read_to_string(home.path().join(".codex/config.toml.roll-backup")).unwrap(), codex_was);
}

/// Each client's managed settings parse as its own format and allow roll's URL alone; a file is
/// written only where it's new and never at a system path.
#[test]
fn policy_exports_allow_roll_alone() {
    let home = tempfile::tempdir().unwrap();
    let api = "http://127.0.0.1:9";
    let only_roll = json!([{ "serverUrl": format!("{api}/v1/mcp*") }]);
    let export = |client: &str| -> Value { serde_json::from_slice(&roll(api, home.path(), &["mcp", "policy", "export", "--for", client]).stdout).unwrap() };

    // Claude Code's managed settings: the managed allowlist alone; a plain-http roll isn't provided.
    assert_eq!(export("claude-code"), json!({ "allowManagedMcpServersOnly": true, "allowedMcpServers": only_roll, "permissions": { "ask": ["mcp__roll__roll_run_destructive"] } }));
    // Copilot's copilot/managed-settings.json.
    assert_eq!(export("copilot"), json!({ "allowedMcpServers": only_roll }));
    // VS Code's policy.json: the array setting as a JSON string.
    let vscode = export("vscode");
    assert_eq!(vscode["ChatAllowManagedMcpServersOnly"], json!(true));
    assert_eq!(serde_json::from_str::<Value>(vscode["ChatAllowedMcpServers"].as_str().unwrap()).unwrap(), only_roll);
    assert_eq!(vscode.as_object().unwrap().len(), 2);

    // A new file, once; never over one, and never a system path.
    let file = home.path().join("policy.json");
    out(&roll(api, home.path(), &["mcp", "policy", "export", "--for", "copilot", "--out", file.to_str().unwrap()]));
    assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&file).unwrap()).unwrap(), json!({ "allowedMcpServers": only_roll }));
    assert!(!roll(api, home.path(), &["mcp", "policy", "export", "--for", "copilot", "--out", file.to_str().unwrap()]).status.success());
    let refused = roll(api, home.path(), &["mcp", "policy", "export", "--for", "vscode", "--out", "/etc/vscode/policy.json"]);
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("system path"));
}

/// Every connect path writes roll's server in search mode (docs/mcp.md, "Toolsets"): `config`,
/// `install` and `plugin` unless `--all-tools`, and `policy export`'s managed server, which its
/// allowlist still matches. Wherever roll writes Claude Code's settings, its destructive run tool
/// asks first (Claude Code's rules go by tool name), next to a person's own rules.
#[tokio::test(flavor = "multi_thread")]
async fn every_connect_path_writes_search_mode() {
    // A server whose MCP endpoint offers no skills: all `plugin` reads.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/v1/mcp", axum::routing::post(|| async { axum::Json(json!({ "jsonrpc": "2.0", "id": 1, "result": { "skills": [] } })) }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let search = format!("{api}/v1/mcp?tools=search");

    let config = out(&roll(&api, h, &["mcp", "config", "cursor"]));
    assert!(config.contains(&format!("\"{search}\"")), "{config}");
    let every = out(&roll(&api, h, &["mcp", "config", "cursor", "--all-tools"]));
    assert!(every.contains(&format!("\"{api}/v1/mcp\"")), "{every}");

    out(&roll(&api, h, &["mcp", "install", "--client", "cursor"]));
    let cursor: Value = serde_json::from_str(&std::fs::read_to_string(h.join(".cursor/mcp.json")).unwrap()).unwrap();
    assert_eq!(cursor["mcpServers"]["roll"]["url"], json!(search));

    // Claude Code: `claude mcp add` (a fake that has no server yet), and the ask rule in its settings.
    let ask = "mcp__roll__roll_run_destructive";
    assert!(out(&roll(&api, h, &["mcp", "config", "claude-code"])).contains(ask));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = h.join("bin");
        write(&bin.join("claude"), "#!/bin/sh\n[ \"$2\" = get ] && exit 1\nexit 0\n");
        std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        write(&h.join(".claude/settings.json"), r#"{"permissions": {"allow": ["mcp__roll"]}, "model": "opus"}"#);
        for _ in 0..2 {
            out(&roll_on(&api, h, bin.to_str().unwrap(), &["mcp", "install", "--client", "claude-code"]));
        }
        let settings: Value = serde_json::from_str(&std::fs::read_to_string(h.join(".claude/settings.json")).unwrap()).unwrap();
        assert_eq!(settings, json!({ "permissions": { "allow": ["mcp__roll"], "ask": [ask] }, "model": "opus" }));
    }

    let plugin = |dir: &str, extra: &[&str]| -> Value {
        let dir = h.join(dir);
        out(&roll(&api, h, &[&["mcp", "plugin", "--out", dir.to_str().unwrap()], extra].concat()));
        let mcp: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("mcp.json")).unwrap()).unwrap();
        mcp["mcpServers"]["roll"]["url"].clone()
    };
    assert_eq!(plugin("plugin", &[]), json!(search));
    assert_eq!(plugin("plugin-all", &["--all-tools"]), json!(format!("{api}/v1/mcp")));

    // Policy export provides an https roll only, in search mode, inside its own allowlist.
    let https = "https://roll.example";
    let managed: Value = serde_json::from_slice(&roll(https, h, &["mcp", "policy", "export", "--for", "claude-code"]).stdout).unwrap();
    assert_eq!(managed["managedMcpServers"]["roll"]["url"], json!(format!("{https}/v1/mcp?tools=search")));
    assert_eq!(managed["allowedMcpServers"], json!([{ "serverUrl": format!("{https}/v1/mcp*") }]));
    assert_eq!(managed["permissions"]["ask"], json!([ask]));
}
