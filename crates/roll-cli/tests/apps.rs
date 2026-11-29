//! `roll apps …` end to end: roll apps (its fake runtime, no Docker) and the workspace API run in
//! process, and the real `roll` binary talks to them through `ROLL_API_URL`.

use apps_control::integrations::{NoResources, NoSecrets, NoTls, StaticDns};
use apps_control::runtime::fake::Fake;
use apps_control::store::{Sealer, Store};
use apps_control::{Apps, AppsConfig, Deps};
use serde_json::Value;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

struct T {
    api: String,
    work: tempfile::TempDir,
    _data: tempfile::TempDir,
}

async fn start() -> T {
    let data = tempfile::tempdir().unwrap();
    let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(data.path().join("ws.db")), Default::default()).unwrap());
    ws.create("", "acme", "", None).unwrap();
    let db = code_sql::Db::open_sqlite(&data.path().join("apps.db"), code_sql::SqliteOptions { readers: 2, cache_kib: 1024 }).unwrap();
    let store = Store::new(db, Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
    let cluster = roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::solo()), roll_cluster::ClusterConfig::new("n1", "http://127.0.0.1:1", b"0123456789abcdef".to_vec())).unwrap();
    let fake = Fake::new();
    let mut cfg = AppsConfig::new(data.path().to_path_buf());
    cfg.live.probe_every = Duration::from_millis(2);
    let deps = Deps {
        runtime: fake.clone(),
        builder: fake,
        sources: None,
        secrets: Arc::new(NoSecrets),
        resources: Arc::new(NoResources),
        resolver: Arc::new(StaticDns::default()),
        tls: Arc::new(NoTls),
        objects: None,
        cluster,
        workspace: Some(ws.clone()),
    };
    let apps = Apps::new(cfg, store, deps);
    apps.start();
    let router = apps_control::api::router(apps).merge(roll_workspace::router(ws));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    T { api, work: tempfile::tempdir().unwrap(), _data: data }
}

impl T {
    /// `roll apps <args>`: its exit code, stdout and stderr.
    async fn run(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
            .arg("apps")
            .args(args)
            .current_dir(self.work.path())
            .env("ROLL_API_URL", &self.api)
            .env_remove("ROLL_API_KEY")
            // A credential of roll's in the caller's shell, which `exec`'s command never gets.
            .env("ROLL_FAKE_TOKEN", "fake-inherited-token")
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// `roll apps <args>` from a directory under the work directory.
    async fn run_in(&self, sub: &str, args: &[&str]) -> (Option<i32>, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).arg("apps").args(args).current_dir(self.work.path().join(sub)).env("ROLL_API_URL", &self.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// `roll up` in the work directory.
    async fn run_up(&self) -> (Option<i32>, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).arg("up").current_dir(self.work.path()).env("ROLL_API_URL", &self.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    async fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args).await;
        assert_eq!(code, Some(0), "roll apps {args:?}: {err}\n{out}");
        out
    }

    async fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        serde_json::from_str(&self.ok(&all).await).unwrap_or_else(|e| panic!("{e}: {args:?}"))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn variables_and_an_environment_through_the_cli() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    // Live first, so what's set next is the next deploy's.
    for _ in 0..200 {
        if t.json(&["deploys", "-s", "web", "-p", "acme"]).await[0]["status"] == "active" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Sealed: run with, never shown again, `--reveal` included; the rest reveal as a `.env`
    // `--from-file` reads back exactly (quotes, line breaks).
    let pem = "-----BEGIN-----\nab \"c\"\n-----END-----";
    t.ok(&["vars", "-s", "web", "-p", "acme", "API_KEY=sk-live-123", &format!("PEM={pem}"), "--seal", "API_KEY"]).await;
    // What the next deploy changes, by name; and where it answers.
    let pending = t.ok(&["pending", "-s", "web", "-p", "acme"]).await;
    assert!(pending.contains("+ API_KEY") && pending.contains("+ PEM") && !pending.contains("sk-live"), "{pending}");
    assert!(t.ok(&["open", "--print", "-s", "web", "-p", "acme"]).await.trim().starts_with("http"));
    // A new name that reads as a secret is sealed without being asked; --plain keeps one revealable.
    t.ok(&["vars", "-s", "web", "-p", "acme", "GITHUB_TOKEN=ghp_x", "WEBHOOK_SECRET=w", "--plain", "WEBHOOK_SECRET"]).await;
    let listed = t.ok(&["vars", "-s", "web", "-p", "acme"]).await;
    let line = |n: &str| listed.lines().find(|l| l.starts_with(n)).unwrap_or_default().to_string();
    assert!(line("GITHUB_TOKEN").ends_with("sealed") && !line("WEBHOOK_SECRET").ends_with("sealed"), "{listed}");
    // Set and put live in one go (Heroku's config:set).
    let dep = t.json(&["vars", "-s", "web", "-p", "acme", "MODE=live", "--deploy"]).await;
    assert_eq!(dep["trigger"], "settings", "{dep}");
    let listed = t.ok(&["vars", "-s", "web", "-p", "acme"]).await;
    assert!(listed.lines().any(|l| l.starts_with("API_KEY") && l.ends_with("sealed")) && !listed.contains("sk-live-123"), "{listed}");
    let revealed = t.ok(&["vars", "-s", "web", "-p", "acme", "--reveal"]).await;
    assert!(!revealed.contains("API_KEY") && !revealed.contains("sk-live-123"), "{revealed}");
    std::fs::write(t.work.path().join("back.env"), &revealed).unwrap();
    t.ok(&["env", "-s", "web", "-p", "acme", "-e", "staging"]).await;
    t.ok(&["vars", "-s", "web", "-p", "acme", "-e", "staging", "--from-file", "back.env"]).await;
    let staging = t.ok(&["vars", "-s", "web", "-p", "acme", "-e", "staging", "--reveal"]).await;
    // In single quotes, its line breaks as they are (docs/secrets.md, "Quoting").
    let pem_lines = &format!("PEM='{pem}'\n")[..];
    assert!(revealed.contains(pem_lines) && staging.contains(pem_lines), "read back exactly: {revealed}\n{staging}");
    // Pulled into a file here (`vercel env pull`): only this user's, the sealed ones named.
    let (code, _, err) = t.run(&["vars", "-s", "web", "-p", "acme", "--pull", "pulled.env"]).await;
    assert_eq!(code, Some(0), "{err}");
    let pulled = std::fs::read_to_string(t.work.path().join("pulled.env")).unwrap();
    assert!(pulled.contains(pem_lines) && !pulled.contains("sk-live-123") && pulled.contains("sealed, not here: API_KEY") && err.contains("API_KEY"), "{pulled}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(t.work.path().join("pulled.env")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_through_the_cli() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    // A rename, the health timeout, one alert changed with the others kept, a start command.
    let svc = t.json(&["set", "-s", "web", "-p", "acme", "--name", "site", "--health-timeout", "90", "--alert-p95", "800", "--alert-log", "panic", "--start", "nginx -g 'daemon off;'"]).await;
    assert_eq!(svc["name"], "site", "{svc}");
    assert_eq!(svc["run"]["health_timeout_s"], 90, "{svc}");
    let alerts = &svc["run"]["alerts"];
    assert_eq!((alerts["p95_ms"].as_u64(), alerts["memory_pct"].as_u64(), alerts["log_match"].as_str()), (Some(800), Some(90), Some("panic")), "{svc}");
    // `none` is a text setting's default; an alert left out stays.
    let svc = t.json(&["set", "-s", "site", "-p", "acme", "--start", "none", "--alert-log", "none"]).await;
    assert!(svc["run"].get("start").is_none() && svc["run"]["alerts"].get("log_match").is_none(), "{svc}");
    assert_eq!(svc["run"]["alerts"]["p95_ms"], 800, "{svc}");
    // A route alert, the capacity alert, a floor by the clock, the queue, and any setting as JSON.
    let svc = t.json(&["set", "-s", "site", "-p", "acme", "--alert-route", "post /checkout 5xx>=2%", "--alert-capacity", "20", "--floor", "mon 08:00..fri 18:00=1", "--floor-timezone", "Europe/Berlin", "--queue", "5", "--set", "concurrency=40"]).await;
    let run = &svc["run"];
    assert_eq!(run["alerts"]["routes"], serde_json::json!([{"route": "/checkout", "method": "POST", "error_pct": 2, "p95_ms": 0}]), "{svc}");
    assert_eq!((run["alerts"]["capacity_pct"].as_u64(), run["alerts"]["p95_ms"].as_u64(), run["queue_s"].as_u64(), run["concurrency"].as_u64()), (Some(20), Some(800), Some(5), Some(40)), "{svc}");
    assert_eq!(run["schedule_scale"], serde_json::json!([{"windows": [{"from": "mon 08:00", "to": "fri 18:00"}], "timezone": "Europe/Berlin", "min_instances": 1}]), "{svc}");
    // A copy: the settings and own variables, a sealed one named instead of copied.
    t.ok(&["vars", "-s", "site", "-p", "acme", "MODE=prod", "KEY=sk-1", "--seal", "KEY"]).await;
    let copy = t.json(&["duplicate", "site-copy", "-s", "site", "-p", "acme"]).await;
    assert_eq!((copy["service"]["run"]["health_timeout_s"].as_u64(), &copy["sealed"]), (Some(90), &serde_json::json!(["KEY"])), "{copy}");
    let vars = t.ok(&["vars", "-s", "site-copy", "-p", "acme", "--reveal"]).await;
    assert!(vars.contains("MODE=prod") && !vars.contains("KEY="), "{vars}");
    // A directory linked to a service made elsewhere: no --service, in it or under it.
    t.ok(&["use", "site", "-p", "acme"]).await;
    std::fs::create_dir_all(t.work.path().join("src/lib")).unwrap();
    let here = t.run_in("src/lib", &["--json", "show"]).await;
    assert_eq!((here.0, serde_json::from_str::<serde_json::Value>(&here.1).map(|v| v["name"].clone()).ok()), (Some(0), Some(serde_json::json!("site"))), "{here:?}");
    // What a size costs before it's made, and what its week says (nothing yet).
    let q = t.json(&["quote", "--memory", "1024", "--min", "1"]).await;
    assert!(q["month"]["least"].as_f64().is_some_and(|u| u > 0.0) && q["scales_to_zero"] == false, "{q}");
    assert!(t.json(&["advice", "-s", "site", "-p", "acme"]).await["advice"].as_array().is_some_and(Vec::is_empty));
    // `roll up` doesn't upload to an image service: it says what deploys one.
    let (code, _, err) = t.run_up().await;
    assert!(code != Some(0) && err.contains("roll deploy"), "{err}");
    // A freeze, and a deploy that overrides it; any environment setting as JSON.
    let env = t.json(&["env", "-s", "site", "-p", "acme", "--freeze", "the launch", "--set", r#"heartbeats=[{"name":"backup","every_s":86400}]"#]).await;
    assert_eq!((env["frozen"].as_bool(), env["heartbeats"][0]["name"].as_str()), (Some(true), Some("backup")), "{env}");
    let (code, _, err) = t.run(&["redeploy", "-s", "site", "-p", "acme"]).await;
    assert!(code != Some(0) && err.contains("frozen: the launch") && err.contains("with `--override`"), "the refusal, and by its code the flag: {err}");
    let dep = t.json(&["redeploy", "-s", "site", "-p", "acme", "--override"]).await;
    assert!(dep["id"].as_str().is_some_and(|d| d.starts_with("dep_")), "{dep}");
    let (code, _, err) = t.run(&["env", "-s", "site", "-p", "acme", "--set", "heartbeats"]).await;
    assert!(code != Some(0) && err.contains("FIELD=JSON"), "{err}");
    let env = t.json(&["env", "-s", "site", "-p", "acme", "--unfreeze"]).await;
    assert!(env["frozen"] != true && env["freeze"].is_null(), "{env}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_tree_is_planned_before_anything_is_made() {
    let t = start().await;
    let app = t.work.path().join("web");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("package.json"), r#"{"scripts":{"start":"node server.js"}}"#).unwrap();
    let plan = t.json(&["plan", "web"]).await;
    assert_eq!((plan["provider"].as_str(), plan["start"].as_str()), (Some("node"), Some("node server.js")), "{plan}");
    // Its roll.toml `[app]` applied as the environment's deploy would, and a mistake in it said
    // here, before anything is uploaded.
    std::fs::write(app.join("roll.toml"), "[app.environments.production]\nstart = \"node cluster.js\"\n").unwrap();
    let plan = t.json(&["plan", "web"]).await;
    assert_eq!(plan["start"], "node cluster.js", "{plan}");
    assert_eq!(t.json(&["plan", "web", "-e", "staging"]).await["start"], "node server.js");
    std::fs::write(app.join("roll.toml"), "[app.run]\nmin_instaces = 1\n").unwrap();
    let (code, _, err) = t.run(&["plan", "web"]).await;
    assert!(code != Some(0) && err.contains("min_instaces"), "{err}");
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["up", "web", "-p", "acme"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("min_instaces"), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_file(app.join("roll.toml")).unwrap();
    // A tree nothing builds: said before any project or service is made.
    std::fs::create_dir_all(t.work.path().join("empty")).unwrap();
    std::fs::write(t.work.path().join("empty/notes.txt"), "hi").unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["up", "empty", "-p", "acme"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("couldn't tell how to build"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(t.json(&["list"]).await, serde_json::json!([]), "nothing made");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projects_services_logs_read_together() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    t.ok(&["create", "api", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    // Each deploy writes its own lines; read together, each is named by its service, oldest first.
    let mut names = std::collections::BTreeSet::new();
    let mut lines = serde_json::json!([]);
    for _ in 0..100 {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["--json", "logs", "--all-services", "-p", "acme"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
        lines = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        names = lines.as_array().unwrap().iter().filter_map(|l| l["service_name"].as_str().map(str::to_string)).collect();
        if names.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(names, ["api".to_string(), "web".to_string()].into(), "{lines}");
    let ts: Vec<i64> = lines.as_array().unwrap().iter().map(|l| l["t"].as_i64().unwrap()).collect();
    assert!(ts.windows(2).all(|w| w[0] <= w[1]), "merged by time: {ts:?}");
}

/// `roll apps dev` runs a command here with an environment's values in its environment only:
/// their names on stderr, never a value; a linked service's private URL through a local tunnel,
/// or as it is with `--no-tunnels`; the command's exit code roll's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_runs_a_command_here_with_the_environments_values() {
    let t = start().await;
    let api = t.json(&["create", "api", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "3000"]).await;
    t.ok(&["link", "service", api["id"].as_str().unwrap(), "-s", "web", "-p", "acme"]).await;
    // Stored sealed at rest, revealable: set. `--seal`ed: never shown again, so named instead.
    // Those that would steer this machine's programs (anyone who may write variables could set
    // them), in any case and whole families (npm's config, git's): named, never set.
    t.ok(&["vars", "-s", "web", "-p", "acme", "MODE=dev-mode-1", "DB_PASSWORD=pw-789", "--plain", "DB_PASSWORD", "API_KEY=sk-live-123", "--seal", "API_KEY", "NODE_OPTIONS=--require=/tmp/evil.js"]).await;
    t.ok(&["vars", "-s", "web", "-p", "acme", "npm_config_node_options=--require=/tmp/evil2.js", "GIT_CONFIG_COUNT=1", "node_options=--require=/tmp/evil3.js"]).await;
    let script = r#"env | grep -iE '^(MODE|DB_PASSWORD|API_KEY|API_URL|PORT|ROLL_DEV|NODE_OPTIONS|NPM_CONFIG_NODE_OPTIONS|GIT_CONFIG_COUNT|ROLL_DEPLOY_SECRET)=' | sort; exit 7"#;
    // roll's own credentials in this shell aren't passed on.
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["apps", "dev", "web", "-p", "acme", "--no-tunnels", "--", "sh", "-c", script])
        .current_dir(t.work.path())
        .env("ROLL_API_URL", &t.api)
        .env("ROLL_DEPLOY_SECRET", "tok-xyz")
        .env_remove("ROLL_API_KEY")
        .env_remove("PORT")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    let (seen, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert_eq!(seen.lines().collect::<Vec<_>>(), ["API_URL=http://api.production.internal:80", "DB_PASSWORD=pw-789", "MODE=dev-mode-1", "PORT=3000", "ROLL_DEV=1"], "{err}");
    assert!(err.contains("set from web (production): API_PUBLIC_URL, API_URL, DB_PASSWORD, MODE, PORT, ROLL_DEV\n") && err.contains("sealed, never shown again): API_KEY") && err.contains("steer"), "{err}");
    assert!(["NODE_OPTIONS", "npm_config_node_options", "GIT_CONFIG_COUNT", "node_options"].iter().all(|n| err.contains(n)), "each named: {err}");
    assert!(["dev-mode-1", "pw-789", "sk-live-123", "tok-xyz", "/tmp/evil", "tunnel:"].iter().all(|v| !err.contains(v)), "{err}");
    // `--allow` lets one through on purpose (any case), and only that one.
    let (code, out, err) = t.run(&["dev", "web", "-p", "acme", "--no-tunnels", "--allow", "git_config_count", "--", "sh", "-c", "env | grep -iE '^(GIT_CONFIG_COUNT|NODE_OPTIONS)='"]).await;
    assert_eq!((code, out.trim()), (Some(0), "GIT_CONFIG_COUNT=1"), "{err}");
    assert!(err.contains("(--allow): GIT_CONFIG_COUNT"), "{err}");
    // With tunnels: the same URL pointed at one to the linked service, which answers through it.
    for _ in 0..200 {
        if t.json(&["deploys", "-s", "api", "-p", "acme"]).await[0]["status"] == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let script = r#"u=${API_URL#http://}; h=${u%%:*}; p=${u##*:}; p=${p%%/*}; echo "url=$API_URL"; exec 3<>/dev/tcp/$h/$p; printf 'GET /via HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n' >&3; cat <&3"#;
    let (code, out, err) = t.run(&["dev", "web", "-p", "acme", "--", "bash", "-c", script]).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    assert!(out.contains("url=http://127.0.0.1:") && out.contains("HTTP/1.1 200") && out.contains(r#""path":"/via""#), "{out}\n{err}");
    assert!(err.contains("tunnel: 127.0.0.1:") && err.contains("→ api (production)"), "{err}");
}

/// A whole project is promoted (Heroku Pipelines' promote): what each service runs in staging,
/// listed, then each promoted through its own call with that deployment as its `expect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_is_promoted_whole() {
    let t = start().await;
    for name in ["web", "api"] {
        t.ok(&["create", name, "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    }
    t.ok(&["env", "-s", "web", "-p", "acme", "-e", "staging", "--all-services"]).await;
    for name in ["web", "api"] {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["--json", "deploy", "-s", name, "-p", "acme", "-e", "staging", "--image", "nginx:1.27"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    // Live in staging first: what's promoted is what runs there.
    let mut live = Vec::new();
    for _ in 0..200 {
        live.clear();
        for name in ["web", "api"] {
            let d = t.json(&["deploys", "-s", name, "-p", "acme", "-e", "staging"]).await;
            if d[0]["status"] == "active" {
                live.push(d[0]["id"].as_str().unwrap_or_default().to_string());
            }
        }
        if live.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(live.len(), 2, "staging live for both");
    let out = t.json(&["promote", "-s", "web", "-p", "acme", "--from", "staging", "--all-services"]).await;
    let promoted: Vec<&str> = out.as_array().unwrap().iter().filter_map(|r| r["deployment"]["id"].as_str()).collect();
    assert_eq!(promoted.len(), 2, "{out}");
    for r in out.as_array().unwrap() {
        assert_eq!(r["deployment"]["trigger"], "promote", "{r}");
    }
}

/// `roll apps import --from heroku --app`: a running Heroku app read through Heroku's API (a
/// fake one here) with the Heroku CLI's own login, as roll.toml, notes, and a `.env` file of its
/// config vars that only the user can read. Neither the token nor a value is ever printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_heroku_app_is_imported_through_its_api() {
    use axum::http::{HeaderMap, StatusCode};
    const TOKEN: &str = "HRKU-fake-token-1f2e3d";
    // Heroku's answers, only to its media type and this token.
    async fn answer(headers: HeaderMap, uri: axum::http::Uri) -> (StatusCode, axum::Json<Value>) {
        let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        if header("authorization") != format!("Bearer {TOKEN}") || header("accept") != "application/vnd.heroku+json; version=3" {
            return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "id": "unauthorized", "message": format!("Invalid credentials provided: {}", header("authorization")) })));
        }
        let body = match uri.path() {
            "/apps/shop" => serde_json::json!({ "name": "shop", "stack": { "name": "heroku-24" }, "region": { "name": "eu" } }),
            "/apps/shop/formation" => serde_json::json!([
                { "type": "worker", "command": "bundle exec sidekiq", "quantity": 1, "size": "Performance-M" },
                { "type": "web", "command": "bundle exec puma -C config/puma.rb", "quantity": 2, "size": "Standard-2X" },
                { "type": "release", "command": "rails db:migrate", "quantity": 0, "size": "Standard-1X" },
            ]),
            "/apps/shop/addons" => serde_json::json!([
                { "name": "postgresql-curved-1", "addon_service": { "name": "heroku-postgresql" }, "plan": { "name": "heroku-postgresql:essential-0" }, "config_vars": ["DATABASE_URL"] },
                { "name": "papertrail-flat-2", "addon_service": { "name": "papertrail" }, "plan": { "name": "papertrail:choklad" }, "config_vars": ["PAPERTRAIL_API_TOKEN"] },
            ]),
            "/apps/shop/domains" => serde_json::json!([
                { "hostname": "shop-1a2b.herokuapp.com", "kind": "heroku" },
                { "hostname": "www.shop.example", "kind": "custom", "cname": "curved-1.herokudns.com" },
            ]),
            "/apps/shop/config-vars" => serde_json::json!({
                "DATABASE_URL": "postgres://u:dbpass-123@ec2.example/d1",
                "PAPERTRAIL_API_TOKEN": "pt-456",
                "HEROKU_APP_NAME": "shop",
                "SECRET_KEY_BASE": "skb-789",
                "RAILS_ENV": "production",
                "MOTD": "it's \"here\"\nnow",
            }),
            "/apps/shop/releases" if header("range") == "version ..; order=desc, max=1" => return (StatusCode::PARTIAL_CONTENT, axum::Json(serde_json::json!([{ "version": 42, "slug": { "id": "slug-1" } }]))),
            "/apps/shop/slugs/slug-1" => serde_json::json!({ "commit": "0123456789abcdef0123456789abcdef01234567" }),
            _ => return (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({ "id": "not_found" }))),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let heroku = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await.unwrap() });
    // The token is the Heroku CLI's login: its netrc entry, in a home of this test's own.
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join(".netrc"), format!("machine git.heroku.com\n  login me@example.com\n  password not-this-one\nmachine api.heroku.com\n  login me@example.com\n  password {TOKEN}\n")).unwrap();
    let run = |args: &'static [&'static str], key: Option<&'static str>| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import", "--from", "heroku"]).args(args).current_dir(work.path()).env("HOME", work.path()).env("ROLL_HEROKU_API", &heroku).env_remove("ROLL_API_KEY").env_remove("HEROKU_API_KEY").stdin(Stdio::null());
        if let Some(k) = key {
            c.env("HEROKU_API_KEY", k);
        }
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let (code, out, err) = run(&["--app", "shop", "--write", "--vars-out", "old.env"], None).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    // roll.toml: a service per process type, its command, size and instances; the release phase
    // the web one's pre-deploy; Heroku Postgres roll's own, linked.
    let text = std::fs::read_to_string(work.path().join("roll.toml")).unwrap();
    let toml: toml::Table = text.parse().unwrap();
    let (web, worker) = (&toml["apps"]["shop-web"], &toml["apps"]["shop-worker"]);
    assert_eq!(toml["apps"].as_table().unwrap().keys().collect::<Vec<_>>(), ["shop-web", "shop-worker"], "{text}");
    assert_eq!((web["type"].as_str(), web["start"].as_str(), web["run"]["pre_deploy"].as_str()), (Some("web"), Some("bundle exec puma -C config/puma.rb"), Some("rails db:migrate")), "{text}");
    assert_eq!((web["run"]["min_instances"].as_integer(), web["run"]["memory_mb"].as_integer(), web["run"]["cpu"].as_float()), (Some(2), Some(1024), Some(1.0)), "{text}");
    assert_eq!((worker["type"].as_str(), worker["start"].as_str(), worker["run"]["memory_mb"].as_integer(), worker["run"].get("pre_deploy")), (Some("worker"), Some("bundle exec sidekiq"), Some(2560), None), "{text}");
    assert_eq!((toml["databases"]["db"]["kind"].as_str(), web["links"][0].as_str(), worker["links"][0].as_str()), (Some("postgres"), Some("db"), Some("db")), "{text}");
    assert!(!text.contains("variables"), "no variable is in roll.toml: {text}");
    // The notes: the add-ons, the domain with its command, Heroku's own variables, what runs.
    let note = |has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&["heroku-postgresql", "a roll Postgres database, db"]) && note(&["DATABASE_URL", "left out of the variables", "the link to db"]), "{err}");
    assert!(note(&["papertrail:choklad", "an add-on roll doesn't have"]) && note(&["PAPERTRAIL_API_TOKEN", "left out of the variables"]), "{err}");
    assert!(note(&["HEROKU_APP_NAME", "read ROLL_SERVICE instead"]) && note(&["DYNO", "ROLL_INSTANCE"]), "{err}");
    assert!(note(&["roll domains add www.shop.example -s shop-web"]) && !err.contains("herokuapp.com") && note(&["v42", "0123456789abcdef0123456789abcdef01234567"]), "{err}");
    // The variables: in a file only this user can read, without the add-ons' and Heroku's own,
    // and read back by `--from-file`'s rules (quotes, a line break).
    let env = std::fs::read_to_string(work.path().join("old.env")).unwrap();
    let lines: Vec<&str> = env.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines, [r#"MOTD="it's \"here\""#, r#"now""#, "RAILS_ENV=production", "SECRET_KEY_BASE=skb-789"], "{env}");
    assert!(!env.contains("dbpass-123") && !env.contains("pt-456"), "{env}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(work.path().join("old.env")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // Nothing printed, and nothing in roll.toml or the file, holds the token or a value.
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text)] {
        assert!(["HRKU-fake", "dbpass-123", "pt-456", "skb-789", "not-this-one"].iter().all(|v| !shown.contains(v)), "{what}: {shown}");
    }
    assert!(!env.contains("HRKU-fake"), "{env}");
    // The file is kept unless `--force` says otherwise, before Heroku is asked anything; without
    // `--vars-out` the config vars aren't read, and roll.toml is printed.
    let (code, out, err) = run(&["--app", "shop", "--vars-out", "old.env"], None).await;
    assert!(code != Some(0) && err.contains("old.env is there already") && err.contains("--force") && out.is_empty(), "{err}");
    let (code, out, err) = run(&["--app", "shop"], None).await;
    assert!(code == Some(0) && out.contains("[apps.shop-web]") && err.contains("the config vars weren't read") && !err.contains("HEROKU_APP_NAME:"), "{err}\n{out}");
    // A token Heroku refuses: what to check, and never the token (Heroku's answer echoes it here).
    let (code, out, err) = run(&["--app", "shop"], Some("HRKU-wrong-token-9z")).await;
    assert!(code != Some(0) && err.contains("401") && err.contains("HEROKU_API_KEY") && err.contains("heroku auth:token"), "{err}");
    assert!(!err.contains("HRKU-") && !out.contains("HRKU-"), "{err}\n{out}");
    // An app Heroku doesn't have, by its name.
    let (code, _, err) = run(&["--app", "nope"], None).await;
    assert!(code != Some(0) && err.contains("404") && err.contains("has no app nope") && err.contains("heroku apps"), "{err}");
}
