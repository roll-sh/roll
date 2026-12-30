//! `roll code …` and the source-control verbs (`roll clone`, `commit`, `push`, `pull`, `land`,
//! `status`, `log`, `show`, `diff`, `change`), the real binary against a real roll code API on a
//! free port: every subcommand, its exit codes (1 unavailable/error, 2 conflict, 3 no work),
//! `--json`, files from disk and stdin, a checkout's flow over git, `watch` following landings,
//! and `delete` refusing to run unattended without `--yes`.

use code_control::{Code, Config};
use pg_storage::{Objects, StorageConfig};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

struct Env {
    api: String,
    work: PathBuf,
    _dir: tempfile::TempDir,
    _code: Arc<Code>,
    /// The API answers 503 to everything while set (roll is down).
    down: Arc<std::sync::atomic::AtomicBool>,
    /// So many landings are carried out and answered with a 502.
    lost: Arc<std::sync::atomic::AtomicUsize>,
    /// Every `Authorization` header the API received.
    auth_seen: Arc<std::sync::Mutex<Vec<String>>>,
}

async fn env(admin_token: Option<&str>) -> Env {
    env_with(|c| c.admin_token = admin_token.map(str::to_string)).await
}

async fn env_with(f: impl FnOnce(&mut Config)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let mut config = Config::local(dir.path().join("home"));
    // Clone URLs are this API's own, so `roll clone` and a checkout's `origin` reach it.
    config.git_url = format!("{api}/git");
    // Review apps are refused without the deployment key.
    config.review.secret_key = Some("test-deployment-key-0123456789abcdef".into());
    f(&mut config);
    let code = Code::open(config, objects).unwrap();
    code.start_reviewer();
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let auth_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (d, seen) = (down.clone(), auth_seen.clone());
    let lost = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gone = lost.clone();
    let router = code_control::api::router(code.clone()).layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
        let (d, seen, gone) = (d.clone(), seen.clone(), gone.clone());
        async move {
            if let Some(a) = req.headers().get("authorization").and_then(|v| v.to_str().ok()) {
                seen.lock().unwrap().push(a.to_string());
            }
            if d.load(std::sync::atomic::Ordering::SeqCst) {
                return axum::response::IntoResponse::into_response((axum::http::StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")], "down"));
            }
            let lands = req.method() == axum::http::Method::POST && req.uri().path().ends_with("/land");
            let answer = next.run(req).await;
            if lands && let Ok(n) = gone.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1)) {
                // Many: roll itself says that it can't tell. Few: nobody says anything.
                return match n > 50 {
                    true => axum::response::IntoResponse::into_response((axum::http::StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")], axum::Json(serde_json::json!({ "error": "busy", "code": "outcome_unknown" })))),
                    false => axum::response::IntoResponse::into_response((axum::http::StatusCode::BAD_GATEWAY, [("retry-after", "0")], "lost")),
                };
            }
            answer
        }
    }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    Env { api, work, _dir: dir, _code: code, down, lost, auth_seen }
}

impl Env {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(args)
            .current_dir(&self.work)
            .env("ROLL_API_URL", &self.api)
            .env("ROLL_CODE_STATE_DIR", self._dir.path().join("state"))
            .env("ROLL_CODE_RETRY_MS", "20")
            // A release file past 16 bytes goes up in parts of 16.
            .env("ROLL_CODE_PART_BYTES", "16")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env("NO_COLOR", "1")
            .env_remove("ROLL_CODE_TOKEN")
            .env_remove("ROLL_AGENT")
            .env_remove("ROLL_CODE_AUTHOR")
            .env_remove("ROLL_API_KEY");
        c
    }

    /// Run `roll` off the async runtime; stdin is empty unless given.
    async fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        let mut c = self.cmd(args);
        let input = stdin.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = c.spawn().expect("run roll");
            let mut sin = child.stdin.take().unwrap();
            if let Some(i) = input {
                sin.write_all(i.as_bytes()).unwrap();
            }
            drop(sin);
            child.wait_with_output().unwrap()
        })
        .await
        .unwrap()
    }

    async fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args, None).await;
        assert!(out.status.success(), "roll {args:?} failed ({:?}):\n{}\n{}", out.status.code(), stdout(&out), stderr(&out));
        stdout(&out)
    }

    async fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let out = self.ok(&all).await;
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("roll {args:?}: not JSON ({e}): {out}"))
    }

    /// Run `roll`, expect exit `code`; its stderr.
    async fn fails(&self, args: &[&str], code: i32) -> String {
        let out = self.run(args, None).await;
        assert_eq!(out.status.code(), Some(code), "roll {args:?}:\n{}\n{}", stdout(&out), stderr(&out));
        stderr(&out)
    }

    /// `roll` in a checkout, with a git that knows Ada and none of this machine's config.
    fn at(&self, dir: &std::path::Path, args: &[&str]) -> Command {
        let mut c = self.cmd(args);
        c.current_dir(dir)
            .env("HOME", self._dir.path())
            .env("XDG_CONFIG_HOME", self._dir.path().join("xdg"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_CONFIG_COUNT");
        c
    }

    fn write(&self, path: &str, content: &str) {
        let p = self.work.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owners_repos_and_reading() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org", "--display-name", "Acme Inc"]).await;
    let owners = e.json(&["code", "owners"]).await;
    assert_eq!(owners[0]["name"], "acme");
    assert_eq!(owners[0]["kind"], "org");
    assert!(e.ok(&["code", "owners"]).await.contains("acme"));

    // Name checks: 0 when free, 1 when taken/reserved/invalid, with the reason.
    let free = e.run(&["code", "name", "fresh-name"], None).await;
    assert!(free.status.success(), "{}", stderr(&free));
    for (name, reason) in [("acme", "taken"), ("dashboard", "reserved"), ("x_y", "invalid")] {
        let out = e.run(&["code", "name", name], None).await;
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert!(format!("{}{}", stdout(&out), stderr(&out)).contains(reason), "{name}: {} {}", stdout(&out), stderr(&out));
    }

    let r = e.json(&["code", "create", "acme/web", "-d", "The site"]).await;
    assert_eq!(r["full_name"], "acme/web");
    assert_eq!(r["description"], "The site");
    let r = e.json(&["code", "create", "acme/secret", "--private", "--default-branch", "trunk"]).await;
    assert_eq!(r["visibility"], "private");
    assert_eq!(r["default_branch"], "trunk");
    let out = e.run(&["code", "create", "acme/web"], None).await;
    assert_eq!(out.status.code(), Some(1), "taken");
    let out = e.run(&["code", "create", "not-a-full-name"], None).await;
    assert!(!out.status.success());

    let repos = e.json(&["code", "repos", "--owner", "acme"]).await;
    assert_eq!(repos.as_array().unwrap().len(), 2);
    assert!(e.ok(&["code", "repos"]).await.contains("acme/web"));
    assert_eq!(e.json(&["code", "repo", "acme/web.git"]).await["clone_url"], format!("{}/git/acme/web.git", e.api));
    assert!(e.ok(&["code", "repo", "acme/web"]).await.contains("acme/web"));

    // Land from local files (path and local=repo/path), then read it back every way.
    e.write("README.md", "# web\n");
    e.write("local/app.ts", "export const app = 1;\n");
    std::fs::write(e.work.join("run.sh"), "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(e.work.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let landed = e
        .json(&["land", "-R", "acme/web", "--base", "main", "-m", "init", "--author", "Ada <ada@x.dev>", "README.md", "local/app.ts=src/app.ts", "run.sh"])
        .await;
    assert_eq!(landed["status"], "landed");
    let cs = landed["changeset"].as_str().unwrap().to_string();

    assert_eq!(e.ok(&["code", "cat", "acme/web", "src/app.ts"]).await, "export const app = 1;\n");
    assert_eq!(e.ok(&["code", "cat", &format!("acme/web@{cs}"), "README.md"]).await, "# web\n");
    let ls = e.ok(&["code", "ls", "acme/web"]).await;
    assert!(ls.contains("src") && ls.contains("README.md") && ls.contains("run.sh"), "{ls}");
    let tree = e.json(&["code", "ls", "acme/web@main", "src"]).await;
    assert_eq!(tree["entries"][0]["path"], "src/app.ts");
    let modes = e.json(&["code", "ls", "acme/web"]).await;
    let run = modes["entries"].as_array().unwrap().iter().find(|x| x["name"] == "run.sh").unwrap();
    assert_eq!(run["mode"], "100755", "the exec bit travels");
    let log = e.ok(&["log", "acme/web", "-n", "5"]).await;
    assert!(log.contains("init"), "{log}");
    let log = e.json(&["log", "acme/web", "src/app.ts"]).await;
    assert_eq!(log["items"].as_array().unwrap().len(), 1);
    assert_eq!(log["items"][0]["author"]["name"], "Ada");
    let show = e.ok(&["show", "acme/web", &cs]).await;
    assert!(show.contains("+export const app = 1;"), "{show}");
    let out = e.run(&["code", "cat", "acme/web", "missing.txt"], None).await;
    assert_eq!(out.status.code(), Some(1));
    let out = e.run(&["code", "repo", "acme/nope"], None).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("not found"), "{}", stderr(&out));

    // Rename keeps working under the new name; delete refuses without --yes when unattended.
    e.ok(&["code", "rename", "acme/web", "site"]).await;
    assert!(e.ok(&["code", "repo", "acme/site"]).await.contains("acme/site"));
    let out = e.run(&["code", "delete", "acme/secret"], None).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--yes"), "{}", stderr(&out));
    assert_eq!(e.json(&["code", "repos"]).await.as_array().unwrap().len(), 2, "nothing deleted");
    e.ok(&["code", "delete", "acme/secret", "--yes"]).await;
    assert_eq!(e.json(&["code", "repos"]).await.as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn landing_changes_checks_and_conflicts() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    let notes = (0..10).map(|i| format!("line {i}\n")).collect::<String>();
    let body = json!({ "message": "init", "files": { "notes.txt": { "content": notes } } }).to_string();
    let base = e.run(&["--json", "land", "-R", "acme/api", "--base", "main", "--stdin-json"], Some(&body)).await;
    assert!(base.status.success(), "{}", stderr(&base));
    let base: Value = serde_json::from_str(&stdout(&base)).unwrap();
    let base = base["changeset"].as_str().unwrap().to_string();

    // A bare files map on stdin, plus a deletion and a binary file from disk.
    std::fs::write(e.work.join("logo.bin"), [0u8, 159, 146, 150, 255]).unwrap();
    let files = json!({ "a.txt": { "content": "a\n" } }).to_string();
    let out = e.run(&["land", "-R", "acme/api", "--base", &base, "-m", "more", "--stdin-json", "logo.bin"], Some(&files)).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(e.ok(&["code", "cat", "acme/api", "a.txt"]).await, "a\n");
    let bin = e.cmd(&["code", "cat", "acme/api", "logo.bin"]).output().unwrap();
    assert_eq!(bin.stdout, [0u8, 159, 146, 150, 255], "binary files round-trip");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "rm a", "--delete", "a.txt"]).await;
    assert_eq!(e.run(&["code", "cat", "acme/api", "a.txt"], None).await.status.code(), Some(1));

    // Same line from a stale base: exit 2 with the path.
    e.write("notes.txt", &notes.replace("line 1\n", "line one\n"));
    e.ok(&["land", "-R", "acme/api", "--base", &base, "-m", "one", "notes.txt"]).await;
    e.write("notes.txt", &notes.replace("line 1\n", "line uno\n"));
    let out = e.run(&["land", "-R", "acme/api", "--base", &base, "-m", "uno", "notes.txt"], None).await;
    assert_eq!(out.status.code(), Some(2), "{} {}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("notes.txt"), "{}", stderr(&out));
    let out = e.run(&["--json", "land", "-R", "acme/api", "--base", &base, "-m", "uno", "notes.txt"], None).await;
    assert_eq!(out.status.code(), Some(2));
    // Usage errors.
    let out = e.run(&["land", "-R", "acme/api", "--base", "main", "notes.txt"], None).await;
    assert!(!out.status.success() && stderr(&out).contains("message"), "{}", stderr(&out));
    let out = e.run(&["land", "-R", "acme/api", "--base", "main", "-m", "x", "../outside"], None).await;
    assert!(!out.status.success());

    // Changes: create from files, list, show by number, check, revise, land; close another.
    e.write("feature.txt", "f1\n");
    let c = e.json(&["change", "create", "acme/api", "-t", "Add feature", "--body", "Why", "--base", "main", "-m", "feature", "feature.txt"]).await;
    let id = c["id"].as_str().unwrap().to_string();
    let num = format!("acme/api#{}", c["number"]);
    assert_eq!(c["title"], "Add feature");
    assert_eq!(c["author"], "roll");
    assert!(e.ok(&["change", "list", "acme/api"]).await.contains("Add feature"));
    assert_eq!(e.json(&["change", "list", "acme/api", "--state", "open"]).await.as_array().unwrap().len(), 1);
    assert_eq!(e.json(&["change", "show", &num]).await["id"], id);
    let c = e.json(&["code", "check", &id, "test", "success", "--url", "https://ci/1", "--summary", "ok"]).await;
    assert_eq!(c["checks"][0]["status"], "success");
    assert!(!e.run(&["code", "check", &id, "test", "great"], None).await.status.success(), "statuses are validated");
    e.write("feature.txt", "f2\n");
    let c = e.json(&["change", "revise", &id, "--base", "main", "-m", "feature v2", "feature.txt"]).await;
    assert_eq!(c["revision"], 2);
    let l = e.json(&["change", "land", &num]).await;
    assert_eq!(l["status"], "landed");
    assert_eq!(e.ok(&["code", "cat", "acme/api", "feature.txt"]).await, "f2\n");
    let other = e.json(&["change", "create", "acme/api", "-t", "Nope", "--changeset", "main"]).await;
    let closed = e.json(&["change", "close", other["id"].as_str().unwrap()]).await;
    assert_eq!(closed["state"], "closed");
    // A conflicting change exits 2 on land.
    e.write("notes.txt", &notes.replace("line 1\n", "line ichi\n"));
    let stale = e.json(&["change", "create", "acme/api", "-t", "Stale", "--base", &base, "-m", "stale", "notes.txt"]).await;
    let out = e.run(&["change", "land", stale["id"].as_str().unwrap()], None).await;
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_queue_tokens_and_watch() {
    let e = env(Some("admin-secret")).await;
    let admin = |args: &[&str]| {
        let mut v = vec!["--token", "admin-secret"];
        v.extend_from_slice(args);
        v.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let run = |args: Vec<String>| {
        let e = &e;
        async move { e.ok(&args.iter().map(String::as_str).collect::<Vec<_>>()).await }
    };
    run(admin(&["code", "owners", "create", "acme", "--org"])).await;
    let token = run(admin(&["code", "token", "create", "acme", "agent"])).await.trim().to_string();
    assert!(token.starts_with("rlc_"), "{token}");
    // Without a token, writes are refused; ROLL_CODE_TOKEN or --token is the owner's.
    let out = e.run(&["code", "create", "acme/q"], None).await;
    assert_eq!(out.status.code(), Some(1));
    let mut c = e.cmd(&["code", "create", "acme/q"]);
    assert!(c.env("ROLL_CODE_TOKEN", &token).output().unwrap().status.success());
    let t = |args: &[&str]| {
        let mut v = vec!["--token", token.as_str()];
        v.extend_from_slice(args);
        v.into_iter().map(str::to_string).collect::<Vec<_>>()
    };

    run(t(&["code", "work", "create", "acme/q", "Fix login", "--label", "auth", "--label", "bug", "-p", "1", "--body", "Steps"])).await;
    run(t(&["code", "work", "create", "acme/q", "Outage", "-p", "0"])).await;
    let list = run(t(&["--json", "code", "work", "list", "acme/q"])).await;
    assert_eq!(serde_json::from_str::<Value>(&list).unwrap().as_array().unwrap().len(), 2);
    let auth = run(t(&["--json", "code", "work", "list", "acme/q", "--label", "auth"])).await;
    assert_eq!(serde_json::from_str::<Value>(&auth).unwrap().as_array().unwrap().len(), 1);

    // claim prints only the id; most urgent first; exit 3 when there's nothing left.
    let id = run(t(&["code", "work", "claim", "acme/q", "--agent", "a1", "--lease", "60"])).await.trim().to_string();
    assert!(id.starts_with("wi_"), "{id}");
    let shown: Value = serde_json::from_str(&run(t(&["--json", "code", "work", "show", &id])).await).unwrap();
    assert_eq!(shown["title"], "Outage");
    assert_eq!(shown["claimed_by"], "a1");
    let id2 = run(t(&["code", "work", "claim", "acme/q", "--agent", "a2", "--label", "auth"])).await.trim().to_string();
    let none = e.run(&t(&["code", "work", "claim", "acme/q", "--agent", "a3"]).iter().map(String::as_str).collect::<Vec<_>>(), None).await;
    assert_eq!(none.status.code(), Some(3));
    assert!(stdout(&none).is_empty());
    run(t(&["code", "work", "heartbeat", &id, "--agent", "a1"])).await;
    let other = e.run(&t(&["code", "work", "heartbeat", &id, "--agent", "a9"]).iter().map(String::as_str).collect::<Vec<_>>(), None).await;
    assert_eq!(other.status.code(), Some(1), "someone else's lease");
    let r: Value = serde_json::from_str(&run(t(&["--json", "code", "work", "release", &id, "--agent", "a1"])).await).unwrap();
    assert_eq!(r["state"], "open");
    let d: Value = serde_json::from_str(&run(t(&["--json", "code", "work", "complete", &id2, "--agent", "a2"])).await).unwrap();
    assert_eq!(d["state"], "done");
    assert!(run(t(&["code", "work", "show", &id2])).await.contains("done"));

    // watch: one line per landing, as it happens.
    let mut child = e.cmd(&["--token", &token, "code", "watch", "acme/q"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    e.write("w.txt", "w\n");
    run(t(&["land", "-R", "acme/q", "--base", "main", "-m", "watched landing", "w.txt"])).await;
    let line = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a watch line");
    let line = if line.contains("watched landing") { line } else { rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() };
    assert!(line.contains("✓") && line.contains("watched landing") && line.contains("cs_"), "{line}");
    child.kill().unwrap();
    let _ = child.wait();

    // watch --json: one JSON object per event.
    let mut child = e.cmd(&["--token", &token, "--json", "code", "watch", "acme/q"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    run(t(&["code", "work", "create", "acme/q", "Watched item"])).await;
    let line = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a json event");
    let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
    assert!(v.to_string().contains("Watched item"), "{v}");
    child.kill().unwrap();
    let _ = child.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_queue_commands() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("a.txt", "a\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "a.txt"]).await;
    let out = e.run(&["code", "queue"], None).await;
    assert!(!out.status.success(), "a repo is required");
    // Switch the repo to the queue.
    let r = e._code.find_repo("acme", "api").unwrap();
    e._code.update_repo(&code_control::Caller::Admin, "acme", "api", &json!({ "land_policy": "queue" })).await.unwrap();
    assert_eq!(e._code.find_repo("acme", "api").unwrap().land_policy, code_control::model::LandPolicy::Queue);

    // `land` on a queue repo queues (exit 0) and says how to watch.
    e.write("b.txt", "b\n");
    let out = e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "add b", "b.txt"]).await;
    assert!(out.contains("queued acme/api #1 at position 1"), "{out}");
    assert!(out.contains("roll code queue acme/api --watch"), "{out}");
    let q = e.json(&["code", "queue", "acme/api"]).await;
    assert_eq!(q["stats"]["depth"], 1);
    let text = e.ok(&["code", "queue", "acme/api"]).await;
    assert!(text.contains("1 queued") && text.contains("#1") && text.contains("add b"), "{text}");

    // A change: draft blocks it, ready lets it in; urgent goes first; dequeue takes it out.
    e.write("c.txt", "c\n");
    let c = e.json(&["change", "create", "acme/api", "-t", "add c", "--base", "main", "c.txt"]).await;
    e.ok(&["change", "draft", "acme/api#2"]).await;
    let out = e.run(&["change", "enqueue", "acme/api#2"], None).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("draft"), "{}", stderr(&out));
    assert!(e.ok(&["change", "ready", "acme/api#2"]).await.contains("ready"));
    let v = e.json(&["change", "enqueue", "acme/api#2", "--urgent"]).await;
    assert_eq!(v["position"], 1);
    assert_eq!(v["change"]["queue"]["lane"], "urgent");
    let out = e.ok(&["change", "dequeue", c["id"].as_str().unwrap()]).await;
    assert!(out.contains("dequeued acme/api #2"), "{out}");
    let out = e.ok(&["change", "land", "acme/api#2"]).await;
    assert!(out.contains("queued acme/api #2"), "{out}");
    // An admin can land around the queue.
    e.write("d.txt", "d\n");
    e.ok(&["change", "create", "acme/api", "-t", "hotfix", "--base", "main", "d.txt"]).await;
    let out = e.ok(&["change", "land", "acme/api#3", "--bypass"]).await;
    assert!(out.contains("✓ landed"), "{out}");

    // Pause and resume print the queue.
    assert!(e.ok(&["code", "queue", "pause", "acme/api"]).await.contains("paused"));
    assert_eq!(e.ok(&["code", "ci", "reset", "acme/api"]).await.trim(), "reset what CI keeps for acme/api");
    let v = e.json(&["code", "queue", "resume", "acme/api"]).await;
    assert_eq!(v["paused"], false);

    // A checkout's push to the default branch is queued as a change too: exit 0, and its place.
    let co = e.work.join("api");
    assert!(e.at(&e.work, &["clone", "acme/api"]).output().unwrap().status.success());
    std::fs::write(co.join("e.txt"), "e\n").unwrap();
    assert!(e.at(&co, &["commit", "-m", "add e"]).output().unwrap().status.success());
    let out = e.at(&co, &["push"]).output().unwrap();
    assert!(out.status.success() && stdout(&out).contains("queued acme/api #4 at position"), "{}\n{}", stdout(&out), stderr(&out));

    // Start the queue: everything lands.
    e._code.start_queues().unwrap();
    for _ in 0..500 {
        if e.json(&["code", "queue", "acme/api"]).await["stats"]["depth"] == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let q = e.json(&["code", "queue", "acme/api"]).await;
    assert_eq!(q["stats"]["depth"], 0, "{q}");
    let text = e.ok(&["code", "queue", "acme/api"]).await;
    assert!(text.contains("recently:") && text.contains("landed"), "{text}");
    let log = e.ok(&["log", "acme/api", "-n", "10"]).await;
    for subject in ["add b", "add c", "hotfix", "add e"] {
        assert!(log.contains(subject), "{log}");
    }
    // Approving a run (here: a trusted change, which is a no-op but allowed).
    let out = e.ok(&["change", "approve", "acme/api#3"]).await;
    assert!(out.contains("approved running acme/api #3"), "{out}");
    let _ = r;
}

/// `roll code release`: a release made with files (one in parts), more uploaded, listed and
/// viewed; downloads land checked against their SHA-256 and never over a file; a file and the
/// release deleted.
#[tokio::test]
async fn releases_and_their_files() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("notes.txt", "1\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "notes.txt"]).await;
    e.write("tool.zip", "small zip");
    e.write("big.bin", "a file of more than sixteen bytes, in parts");
    let r = e.json(&["code", "release", "create", "acme/api", "v1.0.0", "-t", "First", "-n", "the notes", "tool.zip", "big.bin"]).await;
    assert_eq!(r["assets"].as_array().map(Vec::len), Some(2), "{r}");
    assert!(r["assets"][1]["digest"].as_str().is_some_and(|d| d.starts_with("sha256:")), "{r}");
    e.write("extra.txt", "extra");
    e.ok(&["code", "release", "upload", "acme/api", "v1.0.0", "extra.txt"]).await;
    let list = e.ok(&["code", "release", "list", "acme/api"]).await;
    assert!(list.contains("v1.0.0") && list.contains("latest") && list.contains("3 files"), "{list}");
    assert!(e.ok(&["code", "release", "view", "acme/api", "latest"]).await.contains("big.bin"));
    // A file of the same name: refused, or replaced with --clobber (the new one up before the old goes).
    e.write("extra.txt", "extra, again");
    e.fails(&["code", "release", "upload", "acme/api", "v1.0.0", "extra.txt"], 1).await;
    e.ok(&["code", "release", "upload", "acme/api", "v1.0.0", "extra.txt", "--clobber"]).await;
    e.ok(&["code", "release", "download", "acme/api", "v1.0.0", "-p", "extra.txt", "-D", "again"]).await;
    assert_eq!(std::fs::read_to_string(e.work.join("again/extra.txt")).unwrap(), "extra, again");
    assert!(e.ok(&["code", "release", "list", "acme/api"]).await.contains("3 files"));

    // Downloads: the latest's, by pattern, checked; never over a file without --clobber.
    let saved = e.json(&["code", "release", "download", "acme/api", "-p", "*.bin", "-D", "out"]).await;
    assert_eq!(saved.as_array().map(Vec::len), Some(1), "{saved}");
    assert_eq!(std::fs::read_to_string(e.work.join("out/big.bin")).unwrap(), "a file of more than sixteen bytes, in parts");
    e.fails(&["code", "release", "download", "acme/api", "v1.0.0", "-p", "big.bin", "-D", "out"], 1).await;
    e.ok(&["code", "release", "download", "acme/api", "v1.0.0", "-p", "big.bin", "-D", "out", "--clobber"]).await;
    e.fails(&["code", "release", "download", "acme/api", "v1.0.0", "-p", "*.exe"], 1).await;

    e.ok(&["code", "release", "delete-file", "acme/api", "v1.0.0", "extra.txt"]).await;
    assert!(!e.ok(&["code", "release", "view", "acme/api", "v1.0.0"]).await.contains("extra.txt"));
    e.fails(&["code", "release", "delete", "acme/api", "v1.0.0"], 1).await;
    e.ok(&["code", "release", "delete", "acme/api", "v1.0.0", "--yes"]).await;
    e.fails(&["code", "release", "view", "acme/api", "v1.0.0"], 1).await;

    // A draft with generated notes, published later.
    let d = e.json(&["code", "release", "create", "acme/api", "v2.0.0", "--draft", "--generate-notes", "-n", "Intro"]).await;
    assert_eq!(d["draft"], true, "{d}");
    assert!(d["body"].as_str().is_some_and(|b| b.starts_with("Intro\n\n## What's changed")), "{d}");
    e.ok(&["code", "release", "publish", "acme/api", "v2.0.0"]).await;
    assert!(e.ok(&["code", "release", "list", "acme/api"]).await.contains("latest"));
    e.fails(&["code", "release", "publish", "acme/api", "v2.0.0"], 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviews_threads_and_review_apps() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("notes.txt", "1\n2\n3\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "notes.txt"]).await;

    // Rules: one approval.
    let s = e.json(&["code", "review-settings", "acme/api", "--set", "required_approvals=1", "--set", "auto_approve=[{\"paths\":[\"docs/**\"]}]"]).await;
    assert_eq!(s["effective"]["required_approvals"], 1);
    assert!(e.ok(&["code", "review-settings", "acme/api"]).await.contains("required approvals     1"));
    let out = e.run(&["code", "review-settings", "acme/api", "--set", "required_approvals=99"], None).await;
    assert_eq!(out.status.code(), Some(1));

    e.write("notes.txt", "1\ntwo\n3\n");
    let c = e.json(&["change", "create", "acme/api", "-t", "Two", "--base", "main", "-m", "two", "notes.txt"]).await;
    let id = c["id"].as_str().unwrap().to_string();
    let status = e.ok(&["code", "review", &id]).await;
    assert!(status.contains("review pending") && status.contains("0/1 approvals") && status.contains("blocked: needs 1 approval"), "{status}");
    // Landing says why it can't.
    let out = e.run(&["change", "land", &id], None).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("needs 1 approval"), "{}", stderr(&out));

    // A comment review with inline comments (as an agent), then an approval.
    let v = e.json(&["code", "review", &id, "comment", "-m", "a few notes", "--comment", "notes.txt:2=why two?", "--comment", "notes.txt:1-3=```suggestion\none\ntwo\nthree\n```", "--agent", "linter"]).await;
    assert_eq!(v["reviewer"]["kind"], "agent");
    assert_eq!(v["threads"].as_array().unwrap().len(), 2);
    let out = e.run(&["code", "review", &id, "comment", "--comment", "notes.txt:x=bad"], None).await;
    assert!(!out.status.success());
    let threads = e.json(&["code", "thread", "list", &id]).await;
    assert_eq!(threads.as_array().unwrap().len(), 2);
    let list = e.ok(&["code", "thread", "list", &id, "--open"]).await;
    assert!(list.contains("notes.txt:2") && list.contains("[suggestion]"), "{list}");
    let t0 = threads[0]["id"].as_str().unwrap().to_string();
    let t1 = threads[1]["id"].as_str().unwrap().to_string();
    let r = e.json(&["code", "thread", "reply", &t0, "-m", "because", "--agent", "author-bot"]).await;
    assert_eq!(r["comments"].as_array().unwrap().len(), 2);
    let t = e.json(&["code", "thread", "open", &id, "--path", "notes.txt", "--line", "3", "-m", "and three"]).await;
    assert_eq!(t["line"], 3);
    e.ok(&["code", "thread", "resolve", &t0]).await;
    e.ok(&["code", "thread", "unresolve", &t0]).await;
    let applied = e.json(&["code", "thread", "apply", &t1]).await;
    assert_eq!(applied["change"]["revision"], 2);
    assert_eq!(e.ok(&["code", "cat", &format!("acme/api@{}", applied["change"]["head"].as_str().unwrap()), "notes.txt"]).await, "one\ntwo\nthree\n");
    let ok = e.ok(&["code", "review", &id, "approve", "-m", "LGTM"]).await;
    assert!(ok.contains("approve by @admin"), "{ok}");
    let st = e.json(&["code", "review", &id]).await;
    assert_eq!(st["status"]["state"], "approved");
    assert_eq!(st["reviews"].as_array().unwrap().len(), 2);

    // Request a reviewer; dismiss a review.
    let req = e.json(&["code", "review", &id, "request", "roll", "--required"]).await;
    assert_eq!(req[0]["reviewer"]["kind"], "roll");
    assert!(e.ok(&["code", "review", &id]).await.contains("waiting for roll"));
    let rc = e.json(&["code", "review", &id, "request-changes", "-m", "hold on"]).await;
    let out = e.ok(&["code", "review", &id, "dismiss", rc["id"].as_str().unwrap(), "-m", "never mind"]).await;
    assert!(out.contains("dismissed"), "{out}");
    let out = e.run(&["code", "review", &id, "merge"], None).await;
    assert!(!out.status.success() && stderr(&out).contains("unknown review action"));
    let out = e.run(&["code", "review", &id, "dismiss"], None).await;
    assert!(!out.status.success());

    // Review apps.
    let app = e.json(&["code", "review-apps", "create", "acme", "greptile", "--url", "http://127.0.0.1:9/hook", "--event", "change.opened", "--repo", "api", "--required"]).await;
    let app_id = app["app"]["id"].as_str().unwrap().to_string();
    assert!(app["token"].as_str().unwrap().starts_with("rla_"));
    assert!(e.ok(&["code", "review-apps", "list", "acme"]).await.contains("greptile"));
    assert!(e.ok(&["code", "review-apps", "show", &app_id]).await.contains("required"));
    let v = e.json(&["code", "review-apps", "update", &app_id, "--required", "false", "--event", "thread.comment"]).await;
    assert_eq!(v["required"], false);
    let rotated = e.ok(&["code", "review-apps", "rotate", &app_id]).await;
    assert!(rotated.contains("token  rla_") && rotated.contains("secret rls_"), "{rotated}");
    let deliveries = e.json(&["code", "review-apps", "deliveries", &app_id]).await;
    assert!(deliveries.is_array());
    let out = e.run(&["code", "review-apps", "redeliver", &app_id, "dl_nope"], None).await;
    assert_eq!(out.status.code(), Some(1));
    e.ok(&["code", "review-apps", "delete", &app_id]).await;
    assert!(!e.ok(&["code", "review-apps", "list", "acme"]).await.contains("greptile"));
}

/// A mock Anthropic API: one bug on the first added line of every file it's shown.
async fn anthropic_mock() -> String {
    let app = axum::Router::new().fallback(|uri: axum::http::Uri, body: axum::body::Bytes| async move {
        use axum::response::IntoResponse;
        if uri.path().ends_with("/count_tokens") {
            return axum::Json(json!({ "input_tokens": 10 })).into_response();
        }
        let b: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let user = b["messages"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
        let answer = if user.contains("# Thread") {
            json!({ "reply": "Because.", "suggestion": null })
        } else {
            let line: u64 = user.lines().find_map(|l| l.strip_prefix("+ ")).and_then(|r| r.split('|').next()).and_then(|n| n.trim().parse().ok()).unwrap_or(1);
            json!({ "walkthrough": "Edits notes.", "files": [{ "path": "notes.txt", "summary": "edited" }], "diagram": null, "notes": [],
                    "findings": [{ "path": "notes.txt", "side": "new", "start_line": line, "line": line, "severity": "bug", "title": "Odd number",
                                   "body": "Two isn't a word here.", "suggestion": null, "confidence": 0.9 }] })
        };
        axum::Json(json!({ "model": "claude-opus-5-5", "stop_reason": "end_turn", "content": [{ "type": "text", "text": answer.to_string() }],
                           "usage": { "input_tokens": 100, "output_tokens": 20 } }))
        .into_response()
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ai_reviewer_commands() {
    let ai = anthropic_mock().await;
    let e = env_with(|c| {
        c.review.hosted = Some(code_control::ai::Hosted { provider: "anthropic".into(), api_key: "sk-hosted".into(), base_url: Some(ai.clone()), model: None, secondary_model: None });
        c.review.secret_key = Some("0123456789abcdef0123456789abcdef".into());
        c.review.anthropic_url = ai.clone();
    })
    .await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api", "--private"]).await;
    e.write("notes.txt", "1\n2\n3\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "notes.txt"]).await;

    // Settings.
    let off = e.ok(&["code", "reviewer", "acme/api"]).await;
    assert!(off.contains("enabled      false") && off.contains("anthropic · claude-opus-5-5 (hosted)"), "{off}");
    let v = e.json(&["code", "reviewer", "acme/api", "--enable", "--mode", "standard", "--speed", "balanced", "--set", "required=true"]).await;
    assert_eq!(v["effective"]["enabled"], true);
    assert_eq!(v["effective"]["required"], true);
    let out = e.run(&["code", "reviewer", "acme/api", "--mode", "huge"], None).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("reviewer.mode"), "{}", stderr(&out));

    // A change is reviewed on its own; --ai asks again.
    e.write("notes.txt", "1\ntwo\n3\n");
    let c = e.json(&["change", "create", "acme/api", "-t", "Two", "--base", "main", "-m", "two", "notes.txt"]).await;
    let id = c["id"].as_str().unwrap().to_string();
    let mut reviewed = false;
    for _ in 0..200 {
        let st = e.json(&["code", "review", &id]).await;
        if st["reviews"].as_array().unwrap().iter().any(|r| r["reviewer"]["kind"] == "roll" && !r["ai"].is_null()) {
            reviewed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(reviewed, "roll reviewed the change");
    let q = e.ok(&["code", "review", &id, "--ai", "--mode", "deep", "--full"]).await;
    assert!(q.contains("queued: roll will review in deep mode (full)"), "{q}");
    let out = e.run(&["code", "review", &id, "--mode", "deep"], None).await;
    assert!(!out.status.success(), "--mode needs --ai");

    // Usage and billing.
    let mut u = String::new();
    for _ in 0..200 {
        u = e.ok(&["code", "usage", "acme"]).await;
        if u.contains("reviews      2") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(u.contains("reviews      2") && u.contains("standard") && u.contains("deep") && u.contains("acme/api"), "{u}");
    // jobs: both reviews, done, with their mode and how many file groups they took.
    let jobs = e.json(&["code", "jobs", &id]).await;
    assert_eq!(jobs.as_array().unwrap().len(), 2, "{jobs}");
    assert!(jobs.as_array().unwrap().iter().all(|j| j["stage"] == "done"), "{jobs}");
    let text = e.ok(&["code", "jobs", &id]).await;
    assert!(text.contains("deep") && text.contains("done") && text.contains("1/1 groups"), "{text}");
    let uj = e.json(&["code", "usage", "acme", "--month", "2026-01"]).await;
    assert_eq!(uj["totals"]["reviews"], 0);
    let b = e.ok(&["code", "billing", "acme", "--cap", "25", "--on-cap", "standard_only"]).await;
    assert!(b.contains("cap $25.00/month") && b.contains("then standard_only"), "{b}");
    assert!(e.ok(&["code", "billing", "acme", "--cap", "none"]).await.contains("no cap"));
    assert!(!e.run(&["code", "billing", "acme", "--cap", "lots"], None).await.status.success());

    // Bring your own key.
    let p = e.ok(&["code", "provider", "set", "acme", "--api-key", "sk-ant-mine-4321"]).await;
    assert!(p.contains("anthropic") && p.contains("…4321") && !p.contains("mine"), "{p}");
    assert_eq!(e.json(&["code", "provider", "show", "acme"]).await["key_last4"], "4321");
    assert!(e.ok(&["code", "provider", "clear", "acme"]).await.contains("hosted reviewer again"));
    assert!(e.ok(&["code", "provider", "show", "acme"]).await.contains("hosted"));
    assert_eq!(e.json(&["code", "provider", "show", "acme"]).await["provider"], Value::Null);

    // Learnings.
    assert!(e.ok(&["code", "learnings", "list", "acme/api"]).await.contains("no learnings yet"));
    let l = e.json(&["code", "learnings", "add", "acme/api", "Numbers are spelled out", "--path", "*.txt"]).await;
    let lid = l["id"].as_str().unwrap().to_string();
    assert!(e.ok(&["code", "learnings", "list", "acme/api"]).await.contains("Numbers are spelled out (*.txt)"));
    assert!(e.ok(&["code", "learnings", "rm", "acme/api", &lid]).await.contains("forgot"));

    // Search.
    let s = e.ok(&["code", "search", "acme/api", "2"]).await;
    assert_eq!(s.trim(), "notes.txt:2: 2");
    let sj = e.json(&["code", "search", "acme/api", "^[0-9]$", "--regex", "-n", "2"]).await;
    assert_eq!(sj["matches"].as_array().unwrap().len(), 2);
    assert_eq!(sj["truncated"], true);
    assert!(!e.run(&["code", "search", "acme/api", "(", "--regex"], None).await.status.success());
    // `@rev` searches a revision: the resolved changeset comes back.
    let at = e.json(&["code", "search", "acme/api@main", "2"]).await;
    assert!(at["rev"].as_str().unwrap().starts_with("cs_"), "{at}");
    assert_eq!(at["matches"][0]["path"], "notes.txt");
    assert!(!e.run(&["code", "search", "acme/api@no-such-branch", "2"], None).await.status.success());
}

/// `webhooks`, `status`, `blame`, `jobs` and `token list|revoke`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webhooks_statuses_blame_jobs_and_tokens() {
    let e = env_with(|c| {
        c.admin_token = Some("admin-secret".into());
        c.allow_private_webhooks = Some(true);
        c.review_app_retry_ms = 20;
    })
    .await;
    let a = |args: &[&str]| {
        let mut v = vec!["--token", "admin-secret"];
        v.extend_from_slice(args);
        v.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let ok = |args: Vec<String>| {
        let e = &e;
        async move { e.ok(&args.iter().map(String::as_str).collect::<Vec<_>>()).await }
    };
    let js = |args: Vec<String>| {
        let e = &e;
        async move {
            let mut all = vec!["--json".to_string()];
            all.extend(args);
            let out = e.ok(&all.iter().map(String::as_str).collect::<Vec<_>>()).await;
            serde_json::from_str::<Value>(&out).unwrap_or_else(|err| panic!("not JSON ({err}): {out}"))
        }
    };
    ok(a(&["code", "owners", "create", "acme", "--org"])).await;
    ok(a(&["code", "create", "acme/w"])).await;
    e.write("f.txt", "one\ntwo\n");
    ok(a(&["land", "-R", "acme/w", "--base", "main", "-m", "first", "f.txt", "--author", "Ada <ada@roll.sh>"])).await;
    e.write("f.txt", "one\nTWO\nthree\n");
    let landed = js(a(&["land", "-R", "acme/w", "--base", "main", "-m", "second", "f.txt", "--author", "Bo <bo@roll.sh>"])).await;
    let head = landed["changeset"].as_str().unwrap().to_string();

    // A webhook receiver that answers with a short body.
    let got = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let g = got.clone();
    let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        let g = g.clone();
        async move {
            g.lock().unwrap().push(headers.get("x-roll-event").and_then(|v| v.to_str().ok()).unwrap_or("").to_string());
            "ok from receiver"
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    // webhooks create (generated secret printed once), list, update, ping, deliveries, redeliver, delete.
    let out = e.run(&a(&["code", "webhooks", "create", "acme/w", &url, "--event", "landed", "--event", "check"]).iter().map(String::as_str).collect::<Vec<_>>(), None).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.lines().any(|l| l.starts_with("rlw_")), "the secret: {text}");
    assert!(stderr(&out).contains("shown once"));
    let hooks = js(a(&["code", "webhooks", "list", "acme/w"])).await;
    let id = hooks[0]["id"].as_str().unwrap().to_string();
    assert_eq!(hooks[0]["events"], json!(["check", "landed"]));
    // The scheme and host only: the URL itself is kept sealed.
    let listed = ok(a(&["code", "webhooks", "list", "acme/w"])).await;
    assert!(listed.contains(url.trim_end_matches("/hook")) && !listed.contains(&url), "{listed}");
    let updated = js(a(&["code", "webhooks", "update", "acme/w", &id, "--pause"])).await;
    assert_eq!(updated["active"], false);
    let updated = js(a(&["code", "webhooks", "update", "acme/w", &id, "--resume", "--event", "*"])).await;
    assert_eq!(updated["active"], true);
    assert_eq!(updated["events"].as_array().unwrap().len(), code_control::webhooks::EVENTS.len());
    assert_eq!(e.run(&a(&["code", "webhooks", "update", "acme/w", &id]).iter().map(String::as_str).collect::<Vec<_>>(), None).await.status.code(), Some(1), "nothing to change");
    ok(a(&["code", "webhooks", "ping", "acme/w", &id])).await;
    let mut deliveries = Value::Null;
    for _ in 0..200 {
        deliveries = js(a(&["code", "webhooks", "deliveries", "acme/w", &id])).await;
        if deliveries.as_array().unwrap().iter().filter(|d| d["state"] == "delivered").count() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let d = deliveries.as_array().unwrap().iter().find(|d| d["state"] == "delivered").unwrap().clone();
    assert_eq!(d["last_response"], "ok from receiver");
    let human = ok(a(&["code", "webhooks", "deliveries", "acme/w", &id])).await;
    assert!(human.contains("delivered") && human.contains("ok from receiver"), "{human}");
    let again = js(a(&["code", "webhooks", "redeliver", "acme/w", &id, d["id"].as_str().unwrap()])).await;
    assert_eq!(again["id"], d["id"]);
    ok(a(&["code", "webhooks", "delete", "acme/w", &id])).await;
    assert!(js(a(&["code", "webhooks", "list", "acme/w"])).await.as_array().unwrap().is_empty());

    // status: post one, show the combined state; a bad state is refused.
    let posted = js(a(&["code", "status", "acme/w", &head, "success", "--context", "ci/teamcity", "--url", "https://ci.example/1", "--description", "green"])).await;
    assert_eq!(posted["status"]["state"], "success");
    ok(a(&["code", "status", "acme/w", "main", "pending", "--context", "lint"])).await;
    let shown = ok(a(&["code", "status", "acme/w", "main"])).await;
    assert!(shown.contains("pending") && shown.contains("ci/teamcity") && shown.contains("green"), "{shown}");
    assert_eq!(js(a(&["code", "status", "acme/w", "main"])).await["total_count"], 2);
    assert_eq!(e.run(&a(&["code", "status", "acme/w", "main", "great"]).iter().map(String::as_str).collect::<Vec<_>>(), None).await.status.code(), Some(1));

    // blame: aligned, one block per range, lines numbered.
    let b = ok(a(&["code", "blame", "acme/w", "f.txt"])).await;
    let lines: Vec<&str> = b.lines().collect();
    assert_eq!(lines.len(), 3, "{b}");
    assert!(lines[0].contains("Ada") && lines[0].ends_with("1 │ one"), "{b}");
    assert!(lines[1].contains("Bo") && lines[1].ends_with("2 │ TWO"), "{b}");
    assert!(lines[2].ends_with("3 │ three") && !lines[2].contains("Bo"), "a range shows its author once: {b}");
    let width = |l: &str| l.find('│').unwrap();
    assert!(lines.iter().all(|l| width(l) == width(lines[0])), "aligned: {b}");
    let bj = js(a(&["code", "blame", "acme/w@main", "f.txt"])).await;
    assert_eq!(bj["ranges"].as_array().unwrap().len(), 2, "{bj}");
    assert_eq!(e.run(&a(&["code", "blame", "acme/w", "nope.txt"]).iter().map(String::as_str).collect::<Vec<_>>(), None).await.status.code(), Some(1));

    // jobs: none yet.
    e.write("g.txt", "g\n");
    let ch = js(a(&["change", "create", "acme/w", "--title", "t", "--base", "main", "g.txt"])).await;
    let num = format!("acme/w#{}", ch["number"]);
    assert!(ok(a(&["code", "jobs", &num])).await.contains("no AI review jobs"));
    assert_eq!(js(a(&["code", "jobs", &num])).await, json!([]));

    // token list (no secrets) and revoke (stops working at once).
    let token = ok(a(&["code", "token", "create", "acme", "ci"])).await.trim().to_string();
    let listed = js(a(&["code", "token", "list", "acme"])).await;
    let t = listed.as_array().unwrap().iter().find(|t| t["name"] == "ci").unwrap().clone();
    assert!(!listed.to_string().contains(&token));
    let human = ok(a(&["code", "token", "list", "acme"])).await;
    assert!(human.contains("ci") && human.contains("never used") && human.contains(&token[..8]), "{human}");
    let mine = |args: &[&str]| {
        let mut v = vec!["--token", token.as_str()];
        v.extend_from_slice(args);
        v.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    ok(mine(&["code", "repo", "acme/w"])).await;
    assert!(ok(a(&["code", "token", "list", "acme"])).await.contains("used "), "last use shows");
    ok(a(&["code", "token", "revoke", "acme", t["id"].as_str().unwrap()])).await;
    let out = e.run(&mine(&["code", "repo", "acme/w"]).iter().map(String::as_str).collect::<Vec<_>>(), None).await;
    assert_eq!(out.status.code(), Some(1), "a revoked token is refused");
    assert!(got.lock().unwrap().iter().any(|ev| ev == "ping"));
}

/// `roll code bot list|create|show|edit|delete|instructions|memory`: an org's bots, their access,
/// renames, instructions and memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bots_are_made_changed_and_deleted() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/web"]).await;
    assert!(e.ok(&["code", "bot", "list", "acme"]).await.contains("no bots"));

    let auto = e.json(&["code", "bot", "create", "acme/auto"]).await;
    assert_eq!(auto["access_mode"], "full");
    e.ok(&["code", "bot", "delete", "acme/auto"]).await;

    // Its instructions from stdin; write access unless `:read`.
    let out = e.run(&["code", "bot", "create", "acme/rev", "--role", "Reviews changes", "--repo", "acme/web", "--instructions-file", "-"], Some("Be brief.")).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("@rev"), "{}", stdout(&out));
    let shown = e.json(&["code", "bot", "show", "acme/rev"]).await;
    assert_eq!((shown["bot"]["role"].as_str(), shown["bot"]["instructions_rev"].as_i64()), (Some("Reviews changes"), Some(1)), "{shown}");
    assert_eq!(shown["access"], json!([{ "repo": "acme/web", "level": "write" }]));
    assert!(e.ok(&["code", "bot", "list", "acme"]).await.contains("@rev"));

    // A rename, members only, read access: the new path answers.
    let edited = e.json(&["code", "bot", "edit", "acme/rev", "--handle", "reviewer", "--members-only", "--repo", "acme/web:read"]).await;
    assert_eq!((edited["bot"]["handle"].as_str(), edited["bot"]["visibility"].as_str()), (Some("reviewer"), Some("members")), "{edited}");
    assert_eq!(edited["access"], json!([{ "repo": "acme/web", "level": "read" }]));
    assert_eq!(edited["bot"]["access_mode"], "selected");
    assert_eq!(e.json(&["code", "bot", "edit", "acme/reviewer", "--no-repos"]).await["access"], json!([]));
    let full = e.json(&["code", "bot", "edit", "acme/reviewer", "--full-access"]).await;
    assert_eq!(full["bot"]["access_mode"], "full");
    assert_eq!(full["access"], shown["access"]);
    assert!(e.fails(&["code", "bot", "show", "acme/rev"], 1).await.contains("not found"));
    assert!(e.fails(&["code", "bot", "create", "acme/bad-"], 1).await.contains("handle"));
    assert!(e.fails(&["code", "bot", "edit", "acme/reviewer"], 1).await.contains("nothing to change"));

    // Its instructions: a new revision from stdin, then printed.
    let out = e.run(&["code", "bot", "instructions", "acme/reviewer", "--file", "-"], Some("Be brief. Say what you ran.")).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(e.ok(&["code", "bot", "instructions", "acme/reviewer"]).await.contains("Say what you ran."));
    assert_eq!(e.json(&["code", "bot", "instructions", "acme/reviewer"]).await["rev"], 2);
    // Its memory: added, listed, forgotten.
    let m = e.json(&["code", "bot", "memory", "acme/reviewer", "add", "Prefer small commits.", "--repo", "acme/web"]).await;
    assert_eq!((m["repo"].as_str(), m["source"]["kind"].as_str()), (Some("acme/web"), Some("person")), "{m}");
    assert!(e.ok(&["code", "bot", "memory", "acme/reviewer", "--repo", "acme/web"]).await.contains("Prefer small commits."));
    e.ok(&["code", "bot", "memory", "acme/reviewer", "rm", m["id"].as_str().unwrap()]).await;
    assert!(e.ok(&["code", "bot", "memory", "acme/reviewer"]).await.contains("nothing remembered yet"));

    e.ok(&["code", "bot", "delete", "acme/reviewer"]).await;
    assert_eq!(e.json(&["code", "bot", "list", "acme"]).await, json!([]));
}

/// `roll code bot settings|ask|sessions|stop|estop`: the owner's settings are read and set; an ask
/// is a message in the caller's chat with the bot and the CLI follows its turn to its end (here
/// refused: a sandbox home on a server without sandboxes, which it says, exit 1); `--no-wait`
/// prints the chat; sessions list only work; a stop with no session stops the chat, which stays;
/// an emergency stop (a bot's, an owner's) refuses the next ask until it's off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bot_is_asked_listed_and_stopped() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/web"]).await;
    e.ok(&["code", "bot", "create", "acme/rev", "--repo", "acme/web"]).await;
    // An org's bots run on each asker's own plan by default; roll's operator has none, so acme's
    // own plan pays here.
    assert!(e.ok(&["code", "bot", "settings", "acme"]).await.contains("effective_default: asker_plan"));
    let set = e.json(&["code", "bot", "settings", "acme", "--set", "default_credential=owner_plan", "--set", "digest_hour=8"]).await;
    assert_eq!((set["default_credential"].as_str(), set["digest_hour"].as_i64()), (Some("owner_plan"), Some(8)), "{set}");
    assert!(e.fails(&["code", "bot", "settings", "acme", "--set", "default_credential=pool"], 1).await.contains("no pool"));
    let session = e.ok(&["code", "bot", "ask", "acme/rev", "what does main do?", "--no-wait"]).await.trim().to_string();
    assert!(session.starts_with("bss_"), "{session}");
    let err = e.fails(&["code", "bot", "ask", "acme/rev", "and the tests?"], 1).await;
    assert!(err.contains("this server has none"), "it follows the turn to its end: {err}");
    // Both asks are one chat, which isn't work, and stays when stopped.
    let listed = e.ok(&["code", "bot", "sessions", "acme/rev"]).await;
    assert!(listed.contains("no work yet"), "{listed}");
    let stopped = e.json(&["code", "bot", "stop", "acme/rev"]).await;
    assert_eq!((stopped["id"].as_str(), stopped["open"].as_bool(), stopped["turns"].as_array().map(Vec::len)), (Some(session.as_str()), Some(true), Some(2)), "{stopped}");
    // The emergency stop: rev's own, then all of acme's; a turn is refused while one is on.
    assert_eq!(e.json(&["code", "bot", "estop", "acme/rev"]).await["estop"].as_bool(), Some(true));
    let err = e.fails(&["code", "bot", "ask", "acme/rev", "still there?"], 1).await;
    assert!(err.contains("its emergency stop is on"), "{err}");
    assert_eq!(e.json(&["code", "bot", "estop", "acme/rev", "--off"]).await["estop"].as_bool(), Some(false));
    assert!(e.ok(&["code", "bot", "estop", "acme"]).await.contains("acme's bots: stopped"));
    let err = e.fails(&["code", "bot", "ask", "acme/rev", "and now?"], 1).await;
    assert!(err.contains("Bots are stopped for acme"), "{err}");
    assert_eq!(e.json(&["code", "bot", "estop", "acme", "--off"]).await["estop"].as_bool(), Some(false));
}

/// `roll code bot schedule`: a person's own bot asked on a schedule (theirs to set up: the
/// operator's token is refused), changed, run now (a turn in their chat), turned off and removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bot_is_asked_on_a_schedule() {
    let e = env(Some("admin-secret")).await;
    let op = |args: &[&'static str]| -> Vec<&'static str> { ["--token", "admin-secret"].into_iter().chain(args.iter().copied()).collect() };
    e.ok(&op(&["code", "owners", "create", "ada", "--user"])).await;
    e.ok(&op(&["code", "create", "ada/notes"])).await;
    let token = e.ok(&op(&["code", "token", "create", "ada", "cli"])).await.trim().to_string();
    fn as_ada<'a>(token: &'a str, args: &[&'a str]) -> Vec<&'a str> {
        ["--token", token].into_iter().chain(args.iter().copied()).collect()
    }
    let token = token.as_str();
    let ada = |args: &[&'static str]| as_ada(token, args);
    e.ok(&ada(&["code", "bot", "create", "ada/helper", "--repo", "ada/notes"])).await;
    assert!(e.ok(&ada(&["code", "bot", "schedule", "ada/helper"])).await.contains("no schedules"));
    assert!(e.fails(&op(&["code", "bot", "schedule", "ada/helper", "add", "0 9 * * *", "tidy up"]), 1).await.contains("as a person"));
    let err = e.fails(&ada(&["code", "bot", "schedule", "ada/helper", "add", "* * * * *", "tidy up"]), 1).await;
    assert!(err.contains("15 minutes"), "{err}");
    let made = e.json(&ada(&["code", "bot", "schedule", "ada/helper", "add", "0 9 * * 1-5", "tidy up", "--timezone", "Europe/Budapest"])).await;
    let id: &'static str = Box::leak(made["id"].as_str().unwrap().to_string().into_boxed_str());
    assert_eq!((made["enabled"].as_bool(), made["timezone"].as_str(), made["created_by"].as_str()), (Some(true), Some("Europe/Budapest"), Some("ada")), "{made}");
    assert!(e.ok(&ada(&["code", "bot", "schedule", "ada/helper"])).await.contains("next "));
    let run = e.json(&ada(&["code", "bot", "schedule", "ada/helper", "run", id])).await;
    assert_eq!((run["origin"].as_str(), run["session"].as_str().map(|s| s.starts_with("bss_"))), (Some("schedule"), Some(true)), "a turn in ada's chat: {run}");
    let off = e.json(&ada(&["code", "bot", "schedule", "ada/helper", "edit", id, "--enabled", "false", "--message", "tidy up, then say so"])).await;
    assert_eq!((off["enabled"].as_bool(), off["next_run_at"].as_i64(), off["message"].as_str()), (Some(false), None, Some("tidy up, then say so")), "{off}");
    assert!(e.ok(&ada(&["code", "bot", "schedule", "ada/helper"])).await.contains(" off "));
    e.ok(&ada(&["code", "bot", "schedule", "ada/helper", "rm", id])).await;
    assert_eq!(e.json(&ada(&["code", "bot", "schedule", "ada/helper"])).await, json!([]));
}

/// `roll code … | head`: a reader that goes away must end `roll` quietly, not with a panic.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_pipe_ends_quietly() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    for i in 0..40 {
        e.ok(&["code", "create", &format!("acme/repo-{i}"), "--description", &"x".repeat(200)]).await;
    }
    let mut c = e.cmd(&["code", "repos"]);
    let out = tokio::task::spawn_blocking(move || {
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        // Close the read end before roll writes anything.
        drop(child.stdout.take());
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(!stderr(&out).contains("panicked"), "{}", stderr(&out));
}

/// Owners, repos and `land` flags the other tests don't use (`--user`, `ls-repos`, `--github`,
/// `--ref`, `show --json`), every `land` usage error, `token` errors, usage errors exiting 1
/// (2 means a conflict), and an API that isn't running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repo_land_and_usage_edges() {
    let e = env(None).await;
    let o = e.json(&["code", "owners", "create", "ada", "--user", "--display-name", "Ada L"]).await;
    assert_eq!(o["kind"], "user");
    assert!(e.ok(&["code", "owners"]).await.contains("Ada L"));
    assert!(e.ok(&["code", "owners", "create", "acme", "--org"]).await.contains("claimed acme (org)"));
    e.fails(&["code", "owners", "create", "acme"], 1).await;
    e.fails(&["code", "owners", "create", "x_y"], 1).await;
    let made = e.ok(&["code", "create", "acme/api", "-d", "The API"]).await;
    assert!(made.contains("acme/api") && made.contains("main (empty)") && made.contains("The API"), "{made}");
    assert!(e.ok(&["code", "ls-repos", "--owner", "acme"]).await.contains("acme/api"));
    assert!(e.json(&["code", "repos", "--owner", "ada"]).await.as_array().unwrap().is_empty());
    let repo = e.ok(&["code", "repo", "acme/api"]).await;
    assert!(repo.contains("git clone") && repo.contains("landing  post-merge checks") && repo.contains("0 changesets"), "{repo}");
    e.fails(&["code", "repo", "acme"], 1).await;

    // --github takes owner/repo and needs a GitHub App that can see it.
    let err = e.fails(&["code", "create", "acme/gh", "--github", "noslash", "--installation", "1"], 1).await;
    assert!(err.contains("expected owner/repo"), "{err}");
    e.fails(&["code", "create", "acme/gh", "--github", "octo/gh", "--installation", "1"], 1).await;
    assert_eq!(e.json(&["code", "repos", "--owner", "acme"]).await.as_array().unwrap().len(), 1, "nothing created");

    // --ref lands on a branch; the default branch doesn't change.
    e.write("a.txt", "a\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "a.txt"]).await;
    e.write("b.txt", "b\n");
    let out = e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "on a branch", "--ref", "feature/x", "b.txt"]).await;
    assert!(out.contains("✓ landed cs_") && out.contains("on feature/x"), "{out}");
    assert_eq!(e.ok(&["code", "cat", "acme/api@feature/x", "b.txt"]).await, "b\n");
    e.fails(&["code", "cat", "acme/api", "b.txt"], 1).await;
    assert!(e.ok(&["log", "acme/api@feature/x", "-n", "1"]).await.contains("on a branch"));
    assert!(!e.ok(&["log", "acme/api"]).await.contains("on a branch"));
    assert!(e.ok(&["code", "ls", "acme/api@feature/x"]).await.contains("b.txt"));
    let log = e.json(&["log", "acme/api", "-n", "1"]).await;
    let cs = log["items"][0]["id"].as_str().unwrap().to_string();
    let show = e.json(&["show", "acme/api", &cs]).await;
    assert_eq!((show["id"].as_str(), show["files"][0]["path"].as_str()), (Some(cs.as_str()), Some("a.txt")));
    e.fails(&["show", "acme/api", "cs_00000000"], 1).await;

    // land usage errors, each with what's wrong.
    for (args, want) in [
        (vec!["--base", "main", "-m", "x"], "nothing to write"),
        (vec!["--base", "main", "-m", "x", "missing.txt"], "can't read"),
        (vec!["--base", "main", "-m", "x", "--author", "nobody", "a.txt"], "Name <email>"),
        (vec!["--base", "main", "-m", "x", "a.txt", "--delete", "a.txt"], "given twice"),
        (vec!["--base", "main", "-m", "x", "/etc/hostname"], "relative"),
    ] {
        let mut all = vec!["land", "-R", "acme/api"];
        all.extend(args);
        let err = e.fails(&all, 1).await;
        assert!(err.contains(want), "{all:?}: {err}");
    }
    for (stdin, want) in [("nope", "stdin is not JSON"), ("[1]", "must be an object"), (r#"{"files": [1]}"#, "`files` must be an object")] {
        let out = e.run(&["land", "-R", "acme/api", "--base", "main", "-m", "x", "--stdin-json"], Some(stdin)).await;
        assert_eq!(out.status.code(), Some(1), "{stdin}");
        assert!(stderr(&out).contains(want), "{stdin}: {}", stderr(&out));
    }
    // A change's edits say what they were made against; `roll land -R` may leave it to roll.
    let err = e.fails(&["change", "create", "acme/api", "-t", "x", "a.txt"], 1).await;
    assert!(err.contains("--base is required"), "{err}");
    // An unknown ref to build on is the API's error.
    e.fails(&["land", "-R", "acme/api", "--base", "no-such-branch", "-m", "x", "a.txt"], 1).await;

    // Usage errors exit 1, since agents read 2 as a conflict and 3 as no work; help exits 0.
    let err = e.fails(&["land", "-R", "acme/api", "--bogus"], 1).await;
    assert!(err.contains("--bogus"), "{err}");
    e.fails(&["change", "frobnicate"], 1).await;
    e.fails(&["code", "work", "claim", "acme/api"], 1).await;
    e.fails(&["--token", "t", "--json", "change", "land"], 1).await;
    e.fails(&["code"], 1).await;
    e.fails(&["push", "--bogus"], 1).await;
    // Files without the repository, a change that isn't one, a checkout that isn't there.
    let err = e.fails(&["land", "-m", "x", "a.txt"], 1).await;
    assert!(err.contains("roll land -R owner/repo"), "{err}");
    e.fails(&["land", "a.txt"], 1).await;
    let err = e.fails(&["land"], 1).await;
    assert!(err.contains("not in a git checkout"), "{err}");
    for verb in ["code", "land"] {
        let help = e.run(&[verb, "--help"], None).await;
        assert_eq!(help.status.code(), Some(0));
        assert!(stdout(&help).contains("--json"));
    }

    // Tokens: an unknown owner, an unknown token.
    e.fails(&["code", "token", "create", "nobody", "t"], 1).await;
    e.fails(&["code", "token", "revoke", "acme", "tok_nope"], 1).await;
    assert!(e.json(&["code", "token", "list", "acme"]).await.as_array().unwrap().is_empty());

    // rename onto a taken name, delete what isn't there.
    e.ok(&["code", "create", "acme/web"]).await;
    e.fails(&["code", "rename", "acme/web", "api"], 1).await;
    let err = e.fails(&["code", "delete", "acme/nope", "--yes"], 1).await;
    assert!(err.contains("not found"), "{err}");

    // No API at the address: exit 1 and a hint.
    let out = e.cmd(&["code", "repos"]).env("ROLL_API_URL", "http://127.0.0.1:1").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("is rolld running?"), "{}", stderr(&out));
}

/// `change` and `work` flags the other tests don't use: `--work` (id and number), `revise
/// --changeset`, the `ls` aliases, `--state`, `ROLL_AGENT`, every lease command's text, and
/// the errors: priority bounds, someone else's or no lease, landing a landed or closed change
/// (exit 1, not the conflict exit 2), dequeueing what isn't queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn change_and_work_edges() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("a.txt", "a\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "a.txt"]).await;

    // Work.
    let out = e.ok(&["code", "work", "create", "acme/api", "Fix it", "--label", "bug"]).await;
    assert!(out.contains("#1 · Fix it"), "{out}");
    let docs = e.json(&["code", "work", "create", "acme/api", "Docs", "-p", "3"]).await;
    let err = e.fails(&["code", "work", "create", "acme/api", "Too low", "-p", "4"], 1).await;
    assert!(err.contains("--priority is 0"), "{err}");
    assert_eq!(e.json(&["code", "work", "ls", "acme/api"]).await.as_array().unwrap().len(), 2);
    assert!(e.json(&["code", "work", "list", "acme/api", "--state", "done"]).await.as_array().unwrap().is_empty());
    let list = e.ok(&["code", "work", "list", "acme/api"]).await;
    assert!(list.contains("P3") && list.contains("[bug]"), "{list}");
    // ROLL_AGENT stands in for --agent.
    let out = e.cmd(&["code", "work", "claim", "acme/api", "--label", "bug"]).env("ROLL_AGENT", "env-bot").output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let id = stdout(&out).trim().to_string();
    assert!(stderr(&out).contains("claimed #1"), "{}", stderr(&out));
    let shown = e.ok(&["code", "work", "show", "acme/api#1"]).await;
    assert!(shown.contains("claimed by env-bot, lease") && shown.contains("labels bug"), "{shown}");
    let out = e.cmd(&["code", "work", "heartbeat", &id]).env("ROLL_AGENT", "env-bot").output().unwrap();
    assert!(out.status.success() && stdout(&out).contains("lease renewed"), "{}", stderr(&out));
    assert!(e.ok(&["code", "work", "heartbeat", "acme/api#1", "--agent", "env-bot"]).await.contains("lease renewed"));
    e.fails(&["code", "work", "release", &id, "--agent", "intruder"], 1).await;
    assert!(e.ok(&["code", "work", "release", "acme/api#1", "--agent", "env-bot"]).await.contains("released"));
    let err = e.fails(&["code", "work", "heartbeat", &id, "--agent", "env-bot"], 1).await;
    assert!(err.contains("isn't claimed"), "{err}");
    e.ok(&["code", "work", "claim", "acme/api", "--agent", "a1", "--label", "bug"]).await;
    assert!(e.ok(&["code", "work", "complete", "acme/api#1", "--agent", "a1"]).await.contains("· done"));
    assert!(e.ok(&["code", "work", "show", &id]).await.contains("worked on by a1"));
    e.fails(&["code", "work", "show", "wi_nope"], 1).await;
    let err = e.fails(&["code", "work", "show", "acme/api#x"], 1).await;
    assert!(err.contains("expected owner/repo#number"), "{err}");
    e.fails(&["code", "work", "complete", "acme/api"], 1).await;

    // A change for a work item, by id and by number: the item goes to review.
    let wid = docs["id"].as_str().unwrap().to_string();
    e.write("doc.md", "d\n");
    let c = e.json(&["change", "create", "acme/api", "-t", "Docs", "--base", "main", "--work", &wid, "doc.md"]).await;
    assert_eq!(c["work_item"], wid.as_str());
    assert_eq!(e.json(&["code", "work", "show", &wid]).await["state"], "review");
    let num = format!("acme/api#{}", c["number"]);
    let shown = e.ok(&["change", "show", &num]).await;
    assert!(shown.contains(&format!("resolves {wid}")) && shown.contains("Docs") && shown.contains("revision 1"), "{shown}");
    let third = e.json(&["code", "work", "create", "acme/api", "Third"]).await;
    let c2 = e.json(&["change", "create", "acme/api", "-t", "Third", "--changeset", "main", "--work", &third["number"].to_string()]).await;
    assert_eq!(c2["work_item"], third["id"]);
    e.fails(&["change", "create", "acme/api", "-t", "x", "--changeset", "main", "--work", "99"], 1).await;
    assert_eq!(e.json(&["change", "ls", "acme/api", "--state", "open"]).await.as_array().unwrap().len(), 2);

    // revise --changeset points a change at an existing changeset (a branch's head); revise
    // from files takes the title as the message.
    e.write("b.txt", "b\n");
    let br = e.json(&["land", "-R", "acme/api", "--base", "main", "-m", "topic", "--ref", "topic", "b.txt"]).await;
    let r = e.json(&["change", "revise", c["id"].as_str().unwrap(), "--changeset", br["changeset"].as_str().unwrap()]).await;
    assert_eq!((r["revision"].as_u64(), r["head"].as_str()), (Some(2), br["changeset"].as_str()), "{r}");
    e.write("doc.md", "d2\n");
    let out = e.ok(&["change", "revise", &num, "--base", "main", "doc.md"]).await;
    assert!(out.contains("revision 3"), "{out}");

    // check by number, and what show prints of it.
    let out = e.ok(&["code", "check", &num, "lint", "running", "--summary", "linting", "--url", "https://ci.example/9"]).await;
    assert!(out.contains("lint running"), "{out}");
    let shown = e.ok(&["change", "show", &num]).await;
    assert!(shown.contains("check lint") && shown.contains("running") && shown.contains("linting") && shown.contains("https://ci.example/9"), "{shown}");
    e.fails(&["code", "check", "chg_nope", "lint", "success"], 1).await;

    // Not queued: dequeue refuses. A draft can't land; ready, it lands; again is exit 1.
    e.fails(&["change", "dequeue", &num], 1).await;
    assert!(e.ok(&["change", "draft", &num]).await.contains("is a draft"));
    let err = e.fails(&["change", "land", &num], 1).await;
    assert!(err.contains("draft"), "{err}");
    assert!(e.ok(&["change", "ready", &num]).await.contains("is ready"));
    assert!(e.ok(&["change", "land", &num]).await.contains("✓ landed"));
    let err = e.fails(&["change", "land", &num], 1).await;
    assert!(!err.contains("conflict on"), "a landed change isn't a conflict: {err}");
    let out = e.run(&["--json", "change", "land", &num], None).await;
    assert_eq!(out.status.code(), Some(1));
    // Closed: text, then landing it is exit 1 too; a closed change can't be revised.
    let c2n = format!("acme/api#{}", c2["number"]);
    assert!(e.ok(&["change", "close", &c2n]).await.contains(&format!("closed {c2n}").replace('#', " #")));
    e.fails(&["change", "land", &c2n], 1).await;
    e.fails(&["change", "revise", &c2n, "--changeset", "main"], 1).await;
    e.fails(&["change", "show", "acme/api#99"], 1).await;
}

/// `roll code queue <repo> --watch`: the queue, then its events as they happen; with `--json`,
/// one JSON event per line. Following a repo that doesn't exist fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_watch_follows_the_queue() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("a.txt", "a\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "a.txt"]).await;
    e._code.update_repo(&code_control::Caller::Admin, "acme", "api", &json!({ "land_policy": "queue" })).await.unwrap();
    e.fails(&["code", "queue", "acme/nope", "--watch"], 1).await;
    e.fails(&["code", "watch", "acme/nope"], 1).await;

    let follow = |args: &[&str]| {
        let mut child = e.cmd(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        (child, rx)
    };
    let next = |rx: &std::sync::mpsc::Receiver<String>, want: &dyn Fn(&str) -> bool| {
        let mut seen = Vec::new();
        loop {
            let line = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap_or_else(|_| panic!("no matching line in {seen:?}"));
            if want(&line) {
                return line;
            }
            seen.push(line);
        }
    };

    let (mut child, rx) = follow(&["code", "queue", "acme/api", "--watch"]);
    let first = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the queue first");
    assert!(first.starts_with("acme/api · ") && first.contains("0 queued"), "{first}");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    e.write("b.txt", "b\n");
    assert!(e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "add b", "b.txt"]).await.contains("queued"));
    let line = next(&rx, &|l| l.starts_with("· change #1 queued") || l.starts_with("· queue "));
    assert!(line.contains("queued"), "{line}");
    child.kill().unwrap();
    let _ = child.wait();

    let (mut child, rx) = follow(&["--json", "code", "queue", "acme/api", "--watch"]);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    e.write("c.txt", "c\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "add c", "c.txt"]).await;
    let line = next(&rx, &|l| l.contains("add c"));
    let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"));
    assert!(v["event"].is_string() && v["data"].is_object(), "{v}");
    child.kill().unwrap();
    let _ = child.wait();
}

/// Reviewer, billing, provider, learnings, search, webhook, thread, review-app and review flags
/// and errors the other tests don't reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewer_webhook_and_thread_edges() {
    let e = env_with(|c| {
        c.review.secret_key = Some("0123456789abcdef0123456789abcdef".into());
        c.allow_private_webhooks = Some(true);
    })
    .await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("notes.txt", "1\n2\n3\n");
    e.write("src/x.rs", "Two two\n");
    e.write("docs/y.md", "two\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "notes.txt", "src/x.rs", "docs/y.md"]).await;

    // reviewer: --disable, and its usage and value errors.
    assert_eq!(e.json(&["code", "reviewer", "acme/api", "--enable"]).await["effective"]["enabled"], true);
    assert!(e.ok(&["code", "reviewer", "acme/api", "--disable"]).await.contains("enabled      false"));
    e.fails(&["code", "reviewer", "acme/api", "--enable", "--disable"], 1).await;
    e.fails(&["code", "reviewer", "acme/api", "--speed", "warp"], 1).await;
    let err = e.fails(&["code", "reviewer", "acme/api", "--set", "novalue"], 1).await;
    assert!(err.contains("expected key=value"), "{err}");
    e.fails(&["code", "reviewer", "acme/nope"], 1).await;

    // billing: shown without flags; a bad --on-cap.
    assert!(e.ok(&["code", "billing", "acme"]).await.contains("acme: no cap"));
    e.fails(&["code", "billing", "acme", "--on-cap", "explode"], 1).await;
    assert_eq!(e.json(&["code", "billing", "acme", "--on-cap", "pause"]).await["on_cap"], "pause");
    e.fails(&["code", "usage", "nobody"], 1).await;

    // provider: OpenAI-compatible with a base URL and models, the key from ROLL_REVIEW_API_KEY.
    let out = e
        .cmd(&["code", "provider", "set", "acme", "--provider", "openai_compatible", "--base-url", "https://llm.example.com/v1", "--model", "m-large", "--secondary-model", "m-small"])
        .env("ROLL_REVIEW_API_KEY", "sk-env-key-0000-9876")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("openai_compatible · m-large · key …9876") && !text.contains("sk-env"), "{text}");
    let p = e.json(&["code", "provider", "show", "acme"]).await;
    assert_eq!((p["model"].as_str(), p["key_last4"].as_str()), (Some("m-large"), Some("9876")), "{p}");
    assert!(!p.to_string().contains("sk-env-key"));
    e.fails(&["code", "provider", "set", "acme", "--provider", "openai_compatible", "--api-key", "sk-x-1234"], 1).await;
    e.fails(&["code", "provider", "set", "acme", "--provider", "gemini", "--api-key", "sk-x-1234"], 1).await;
    let out = e.cmd(&["code", "provider", "set", "acme"]).env_remove("ROLL_REVIEW_API_KEY").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "no key: {}", stderr(&out));

    // learnings: a repo-wide one, and forgetting what isn't there.
    let l = e.json(&["code", "learnings", "add", "acme/api", "Prefer early returns"]).await;
    assert!(l["path"].is_null());
    assert!(e.ok(&["code", "learnings", "list", "acme/api"]).await.contains("Prefer early returns"));
    e.fails(&["code", "learnings", "rm", "acme/api", "lrn_nope"], 1).await;

    // search: --case and --path.
    assert_eq!(e.ok(&["code", "search", "acme/api", "Two", "--case"]).await.trim(), "src/x.rs:1: Two two");
    assert_eq!(e.ok(&["code", "search", "acme/api", "two", "--path", "docs/**"]).await.trim(), "docs/y.md:1: two");
    assert_eq!(e.ok(&["code", "search", "acme/api", "two", "--path", "nowhere/**"]).await.trim(), "");
    e.fails(&["code", "search", "acme/nope", "two"], 1).await;

    // webhooks: none yet; your own secret (not printed back) and created paused; refusals.
    assert!(e.ok(&["code", "webhooks", "list", "acme/api"]).await.contains("no webhooks"));
    let out = e.run(&["code", "webhooks", "create", "acme/api", "http://127.0.0.1:9/h", "--secret", "my-own-secret-123456", "--inactive"], None).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("paused") && !stdout(&out).contains("my-own-secret") && !stderr(&out).contains("shown once"), "{}", stdout(&out));
    let hooks = e.json(&["code", "webhooks", "list", "acme/api"]).await;
    let hid = hooks[0]["id"].as_str().unwrap().to_string();
    assert_eq!((hooks[0]["active"].as_bool(), hooks[0]["events"].clone()), (Some(false), json!(["landed"])), "the default event");
    e.fails(&["code", "webhooks", "create", "acme/api", "http://127.0.0.1:9/h", "--secret", "short"], 1).await;
    e.fails(&["code", "webhooks", "create", "acme/api", "http://127.0.0.1:9/h", "--event", "nope"], 1).await;
    let v = e.json(&["code", "webhooks", "update", "acme/api", &hid, "--url", "http://127.0.0.1:10/other", "--secret", "another-secret-123456"]).await;
    assert_eq!(v["url"], "http://127.0.0.1:10");
    e.fails(&["code", "webhooks", "update", "acme/api", &hid, "--pause", "--resume"], 1).await;
    for args in [vec!["ping", "acme/api", "wh_nope"], vec!["delete", "acme/api", "wh_nope"], vec!["deliveries", "acme/api", "wh_nope"], vec!["redeliver", "acme/api", hid.as_str(), "dl_nope"]] {
        let mut all = vec!["code", "webhooks"];
        all.extend(args);
        e.fails(&all, 1).await;
    }

    // threads: a range on the old side; applying one comment's suggestion out of two.
    e.write("notes.txt", "1\ntwo\n3\n");
    let c = e.json(&["change", "create", "acme/api", "-t", "Two", "--base", "main", "-m", "two", "notes.txt"]).await;
    let id = c["id"].as_str().unwrap().to_string();
    let t = e.json(&["code", "thread", "open", &id, "--path", "notes.txt", "--line", "2", "--start-line", "1", "--side", "old", "-m", "was 1-2"]).await;
    assert_eq!((t["start_line"].as_u64(), t["line"].as_u64(), t["side"].as_str()), (Some(1), Some(2), Some("old")), "{t}");
    assert!(e.ok(&["code", "thread", "list", &id]).await.contains("notes.txt:1-2 (old)  open"));
    let opened = e.ok(&["code", "thread", "open", &id, "--path", "notes.txt", "--line", "3", "-m", "three?"]).await;
    assert!(opened.contains("notes.txt:3  open") && opened.contains("three?"), "{opened}");
    let th = e.json(&["code", "thread", "open", &id, "--path", "notes.txt", "--line", "2", "-m", "```suggestion\nTWO\n```"]).await;
    let th_id = th["id"].as_str().unwrap().to_string();
    let first = th["comments"][0]["id"].as_str().unwrap().to_string();
    e.ok(&["code", "thread", "reply", &th_id, "-m", "```suggestion\nDos\n```"]).await;
    e.fails(&["code", "thread", "apply", &th_id, "--comment", "cm_nope"], 1).await;
    let applied = e.ok(&["code", "thread", "apply", &th_id, "--comment", &first]).await;
    assert!(applied.contains("applied: change #1 is at revision 2"), "{applied}");
    let head = e.json(&["change", "show", &id]).await["head"].as_str().unwrap().to_string();
    assert_eq!(e.ok(&["code", "cat", &format!("acme/api@{head}"), "notes.txt"]).await, "1\nTWO\n3\n", "the first suggestion, not the latest");
    assert!(e.ok(&["code", "thread", "resolve", &th_id]).await.contains("resolved"));
    assert!(!e.ok(&["code", "thread", "list", &id, "--open"]).await.contains(&th_id));
    // Unresolved again; its line changed with the suggestion, so it's outdated now.
    let un = e.ok(&["code", "thread", "unresolve", &th_id]).await;
    assert!(un.contains("notes.txt:2  outdated"), "{un}");
    for args in [vec!["reply", "th_nope", "-m", "x"], vec!["resolve", "th_nope"], vec!["list", "chg_nope"]] {
        let mut all = vec!["code", "thread"];
        all.extend(args);
        e.fails(&all, 1).await;
    }

    // review: what request and dismiss need, an unknown review, an unknown change.
    assert!(e.fails(&["code", "review", &id, "request"], 1).await.contains("whom?"));
    e.fails(&["code", "review", &id, "dismiss", "rv_nope"], 1).await;
    e.fails(&["code", "review", "chg_nope"], 1).await;
    e.fails(&["code", "review", &id, "approve", "--comment", "nocolon"], 1).await;
    let out = e.ok(&["code", "review", &id, "comment", "-m", "a note", "--comment", "old:notes.txt:2=was 2"]).await;
    assert!(out.contains("comment by") && out.contains("with 1 comment"), "{out}");
    assert!(e.ok(&["code", "review", &id, "request", "@ada"]).await.contains("requested a review from @ada"));
    e.fails(&["code", "review-settings", "acme/api", "--set", "novalue"], 1).await;
    e.fails(&["code", "jobs", "acme/api#99"], 1).await;
    e.fails(&["code", "status", "acme/api", "no-such-branch"], 1).await;
    e.fails(&["code", "blame", "acme/nope", "notes.txt"], 1).await;

    // review apps: --active false, and refusals.
    let app = e.json(&["code", "review-apps", "create", "acme", "bot", "--url", "http://127.0.0.1:9/h"]).await;
    let app_id = app["app"]["id"].as_str().unwrap().to_string();
    let v = e.json(&["code", "review-apps", "update", &app_id, "--active", "false", "--url", "http://127.0.0.1:10/new", "--repo", "api"]).await;
    assert_eq!((v["active"].as_bool(), v["webhook_url"].as_str()), (Some(false), Some("http://127.0.0.1:10")), "{v}");
    e.fails(&["code", "review-apps", "show", "app_nope"], 1).await;
    e.fails(&["code", "review-apps", "create", "acme", "x", "--url", "http://127.0.0.1:9/h", "--event", "bogus"], 1).await;
    e.fails(&["code", "review-apps", "list", "nobody"], 1).await;
}

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// GitHub's REST API, as far as the fallback uses it: pull requests opened (body, token).
async fn github_pulls() -> (String, Arc<std::sync::Mutex<Vec<(String, Value)>>>) {
    use axum::routing::post;
    let opened: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Arc::default();
    let o = opened.clone();
    let router = axum::Router::new().route(
        "/repos/{o}/{r}/pulls",
        post(move |headers: axum::http::HeaderMap, axum::Json(b): axum::Json<Value>| {
            let o = o.clone();
            async move {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                o.lock().unwrap().push((auth, b));
                axum::Json(json!({ "number": 7, "html_url": "https://github.example/acme/app/pull/7", "state": "open" }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, opened)
}

/// A landing whose answer is lost lands once, however often it's sent. If no answer comes at all, `roll land` says so, opens nothing
/// elsewhere, and names the landing: run again with that name, it says where it landed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_landing_without_an_answer_lands_once() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/app"]).await;
    e.write("one.txt", "1\n");
    e.ok(&["land", "-R", "acme/app", "one.txt", "-m", "init"]).await;
    let times = async |m: &str| e.json(&["log", "-R", "acme/app"]).await.to_string().matches(&format!("\"{m}\"")).count();
    e.lost.store(2, std::sync::atomic::Ordering::SeqCst);
    e.write("one.txt", "2\n");
    e.ok(&["land", "-R", "acme/app", "one.txt", "-m", "lost twice"]).await;
    assert_eq!(times("lost twice").await, 1);

    e.lost.store(100, std::sync::atomic::Ordering::SeqCst);
    e.write("one.txt", "3\n");
    let out = e.run(&["land", "-R", "acme/app", "one.txt", "-m", "no answer"], None).await;
    let said = stderr(&out);
    assert!(!out.status.success() && said.contains("may have landed"), "{said}");
    let key = said.split("--key ").nth(1).unwrap().split(':').next().unwrap().to_string();
    e.lost.store(0, std::sync::atomic::Ordering::SeqCst);
    e.ok(&["land", "-R", "acme/app", "one.txt", "-m", "no answer", "--key", &key]).await;
    assert_eq!(times("no answer").await, 1);
}

/// roll is down (503s past the retry budget). `land` on a GitHub-connected repo pushes a branch
/// to GitHub and opens a pull request with the user's own token, which never reaches roll, and
/// records the intent; a native repo gets a clear error. Once roll is back and has the pull
/// request as a change, the next command lands it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn land_falls_back_to_a_github_pull_request_while_roll_is_down() {
    // GitHub: its git side is another roll code with real history, its REST API a stub.
    let gh = env(None).await;
    gh.ok(&["code", "owners", "create", "acme", "--org"]).await;
    gh.ok(&["code", "create", "acme/app"]).await;
    let gh_token = gh.ok(&["code", "token", "create", "acme", "me"]).await.trim().to_string();
    let seed = gh._dir.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git_in(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README.md"), "# app\n").unwrap();
    git_in(&seed, &["add", "-A"]);
    git_in(&seed, &["commit", "-qm", "initial"]);
    git_in(&seed, &["push", "-q", &format!("{}/git/acme/app.git", gh.api), "main"]);
    let (rest, opened) = github_pulls().await;

    // roll: acme/app is connected to that GitHub repo, acme/lib is native.
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/app"]).await;
    e.ok(&["code", "create", "acme/lib"]).await;
    let link = json!({
        "installation_id": 1, "owner": "acme", "repo": "app", "url": format!("{}/git/acme/app", gh.api),
        "default_branch_protected": null, "mirror": { "state": "ok", "last_push_at": null, "behind": 0, "error": null },
        "remote_head": null, "connected": true,
    });
    e._code.db.sql().execute("UPDATE repos SET source = 'github', github = ? WHERE name = 'app'", [link.to_string()]).unwrap();
    e.ok(&["code", "repo", "acme/app"]).await;
    e.ok(&["code", "repo", "acme/lib"]).await;

    e.down.store(true, std::sync::atomic::Ordering::SeqCst);
    e.write("new.txt", "written while roll was down\n");
    let out = e.cmd(&["land", "-R", "acme/app", "new.txt", "-m", "while roll was down", "--base", "main"]).env("GH_TOKEN", &gh_token).env("ROLL_GITHUB_API_URL", &rest).output().unwrap();
    assert!(out.status.success(), "{}\n{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("queued on GitHub as pull request #7"), "{}", stdout(&out));
    let (auth, pr) = opened.lock().unwrap()[0].clone();
    assert_eq!(auth, format!("Bearer {gh_token}"));
    assert_eq!(pr["base"], "main");
    let branch = pr["head"].as_str().unwrap().to_string();
    assert!(branch.starts_with("roll/queued-"), "{branch}");
    assert_eq!(gh.ok(&["code", "cat", &format!("acme/app@{branch}"), "new.txt"]).await, "written while roll was down\n");
    assert!(!e.auth_seen.lock().unwrap().iter().any(|a| a.contains(&gh_token)), "the GitHub token went to roll");
    let native = e.cmd(&["land", "-R", "acme/lib", "new.txt", "-m", "x", "--base", "main"]).env("GH_TOKEN", &gh_token).output().unwrap();
    assert_eq!(native.status.code(), Some(1));
    assert!(stderr(&native).contains("native roll repo"), "{}", stderr(&native));
    assert!(e.ok(&["code", "queued"]).await.contains("PR #7"));

    // A landing without an answer, run again by its name while roll is down: nothing is opened for it.
    let landing = |key: &[&str]| {
        let args = [&["land", "-R", "acme/app", "new.txt", "-m", "no answer", "--base", "main"], key].concat();
        let out = e.cmd(&args).env("GH_TOKEN", &gh_token).env("ROLL_GITHUB_API_URL", &rest).output().unwrap();
        assert!(!out.status.success(), "{}", stdout(&out));
        stderr(&out)
    };
    e.down.store(false, std::sync::atomic::Ordering::SeqCst);
    e.lost.store(100, std::sync::atomic::Ordering::SeqCst);
    let said = landing(&[]);
    let key = said.split("--key ").nth(1).unwrap().split(':').next().unwrap().to_string();
    e.lost.store(0, std::sync::atomic::Ordering::SeqCst);
    e.down.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(landing(&["--key", &key]).contains(&format!("--key {key}")));
    assert_eq!(opened.lock().unwrap().len(), 1);

    // roll is back and has ingested the pull request (a webhook or the reconcile; here, by hand).
    e.down.store(false, std::sync::atomic::Ordering::SeqCst);
    let c = e.json(&["change", "create", "acme/app", "-t", "while roll was down", "new.txt", "--base", "main"]).await;
    e._code.db.sql().execute("UPDATE changes SET github_pr = 7 WHERE id = ?", [c["id"].as_str().unwrap()]).unwrap();
    let out = e.run(&["code", "queued"], None).await;
    assert!(stderr(&out).contains("pull request #7") && stderr(&out).contains("landed"), "{}", stderr(&out));
    assert!(stdout(&out).contains("nothing queued"), "{}", stdout(&out));
    assert_eq!(e.json(&["change", "show", c["id"].as_str().unwrap()]).await["state"], "landed");
}

/// GitLab, as far as the fallback uses it: merge requests opened (token, body) on its REST API,
/// and git passed through to `git` (another roll code), so both are one origin as on a real host.
async fn gitlab_merge_requests(git: String) -> (String, Arc<std::sync::Mutex<Vec<(String, Value)>>>) {
    use axum::routing::post;
    let opened: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Arc::default();
    let o = opened.clone();
    let http = reqwest::Client::new();
    let pass = move |method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
        let (http, git) = (http.clone(), git.clone());
        async move {
            // Hop-by-hop headers and the body's framing stay with each connection.
            use axum::http::header::{ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, HOST, TRANSFER_ENCODING};
            let own = |k: &axum::http::HeaderName| [HOST, CONNECTION, CONTENT_LENGTH, TRANSFER_ENCODING, ACCEPT_ENCODING].contains(k);
            let mut req = http.request(method, format!("{git}{}", uri.path_and_query().map_or("", |p| p.as_str()))).body(body);
            for (k, v) in headers.iter().filter(|(k, _)| !own(k)) {
                req = req.header(k, v);
            }
            let res = req.send().await.unwrap();
            let mut out = axum::http::Response::builder().status(res.status());
            for (k, v) in res.headers().iter().filter(|(k, _)| !own(k)) {
                out = out.header(k, v);
            }
            out.body(axum::body::Body::from(res.bytes().await.unwrap())).unwrap()
        }
    };
    let router = axum::Router::new().fallback(pass).route(
        "/api/v4/projects/{project}/merge_requests",
        post(move |headers: axum::http::HeaderMap, axum::Json(b): axum::Json<Value>| {
            let o = o.clone();
            async move {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                o.lock().unwrap().push((auth, b.clone()));
                axum::Json(json!({
                    "iid": 7, "state": "opened", "title": b["title"], "source_branch": b["source_branch"], "target_branch": b["target_branch"],
                    "source_project_id": 1, "target_project_id": 1, "web_url": "https://gitlab.example/acme/app/-/merge_requests/7",
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, opened)
}

/// roll is down, and acme/app is connected to GitLab: `land` pushes a branch there and opens a
/// merge request with the login git's credential helper has for the host (never asked for, never
/// sent to roll), and queues the land as it does for GitHub.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn land_falls_back_to_a_merge_request_on_another_host() {
    // GitLab: its git side is another roll code with real history, its REST API a stub.
    let gl = env(None).await;
    gl.ok(&["code", "owners", "create", "acme", "--org"]).await;
    gl.ok(&["code", "create", "acme/app"]).await;
    let token = gl.ok(&["code", "token", "create", "acme", "me"]).await.trim().to_string();
    let seed = gl._dir.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git_in(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README.md"), "# app\n").unwrap();
    git_in(&seed, &["add", "-A"]);
    git_in(&seed, &["commit", "-qm", "initial"]);
    git_in(&seed, &["push", "-q", &format!("{}/git/acme/app.git", gl.api), "main"]);
    let (rest, opened) = gitlab_merge_requests(gl.api.clone()).await;

    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/app"]).await;
    let remote = json!({
        "kind": "gitlab", "connection": "hc_1", "base_url": rest, "path": "acme/app", "id": "1",
        "web_url": format!("{rest}/acme/app"), "clone_url": format!("{rest}/git/acme/app.git"),
        "mirror": { "state": "ok", "last_push_at": null, "behind": 0, "error": null }, "connected": true,
    });
    e._code.db.sql().execute("UPDATE repos SET source = 'gitlab', remote = ? WHERE name = 'app'", [remote.to_string()]).unwrap();
    e.ok(&["code", "repo", "acme/app"]).await;

    e.down.store(true, std::sync::atomic::Ordering::SeqCst);
    e.write("new.txt", "written while roll was down\n");
    let helper = format!("!f() {{ test \"$1\" = get && echo username=oauth2 && echo password={token}; }}; f");
    let out = e
        .cmd(&["land", "-R", "acme/app", "new.txt", "-m", "while roll was down", "--base", "main"])
        // A GITLAB_TOKEN is gitlab.com's (no GITLAB_HOST): never sent to this host.
        .env("GITLAB_TOKEN", "glpat-for-gitlab-com")
        .env_remove("GITLAB_HOST")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "credential.helper")
        .env("GIT_CONFIG_VALUE_0", &helper)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}\n{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("queued on GitLab as merge request #7"), "{}", stdout(&out));
    let (auth, mr) = opened.lock().unwrap()[0].clone();
    assert_eq!(auth, format!("Bearer {token}"));
    assert_eq!(mr["target_branch"], "main");
    let branch = mr["source_branch"].as_str().unwrap().to_string();
    assert!(branch.starts_with("roll/queued-"), "{branch}");
    assert_eq!(gl.ok(&["code", "cat", &format!("acme/app@{branch}"), "new.txt"]).await, "written while roll was down\n");
    assert!(!e.auth_seen.lock().unwrap().iter().any(|a| a.contains(&token)), "the host's token went to roll");
    assert!(opened.lock().unwrap().iter().all(|(a, _)| !a.contains("glpat-for-gitlab-com")), "gitlab.com's token went to another host");
    assert!(e.ok(&["code", "queued"]).await.contains("MR #7"));
}

/// A checkout on the default branch, as its owner's token on a daemon that needs one: `roll clone`
/// of a private, empty repo, `roll commit` and `roll push` land the first commit; then, with
/// another landing in between, a push from the stale base lands rebased and the checkout ends on
/// the landed head with its uncommitted work as it was; `roll pull` takes a later landing under
/// that work; a landing that conflicts exits 2 with the path. The token is never in the
/// checkout's config.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checkout_lands_from_a_stale_base_and_keeps_uncommitted_work() {
    let e = env(Some("admin-secret")).await;
    e.ok(&["--token", "admin-secret", "code", "owners", "create", "acme", "--org"]).await;
    let token = e.ok(&["--token", "admin-secret", "code", "token", "create", "acme", "ada"]).await.trim().to_string();
    let roll = |dir: &std::path::Path, args: &[&str]| e.at(dir, args).env("ROLL_CODE_TOKEN", &token).stdin(Stdio::null()).output().unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let out = roll(dir, args);
        assert!(out.status.success(), "roll {args:?} failed ({:?}):\n{}\n{}", out.status.code(), stdout(&out), stderr(&out));
        stdout(&out)
    };
    ok(&e.work, &["code", "create", "acme/web", "--private"]);
    assert!(!e.at(&e.work, &["clone", "acme/web", "anonymous"]).stdin(Stdio::null()).output().unwrap().status.success(), "a private repo needs the token");

    // An empty repo: clone it, commit everything in one call, push: it lands.
    assert!(ok(&e.work, &["clone", "acme/web"]).contains("cloned acme/web into web (empty"));
    let web = e.work.join("web");
    let notes: String = (0..20).map(|i| format!("line {i}\n")).collect();
    std::fs::write(web.join("notes.txt"), &notes).unwrap();
    std::fs::write(web.join("README.md"), "# web\n").unwrap();
    let out = ok(&web, &["commit", "-m", "initial"]);
    assert!(out.contains("on main · 2 files changed"), "{out}");
    assert!(ok(&web, &["commit", "-m", "again"]).contains("nothing to commit"));
    assert!(ok(&web, &["push"]).contains("✓ landed"));
    assert!(ok(&web, &["push"]).contains("nothing to push"));

    // Someone lands on main meanwhile; this checkout, behind it, edits another line with other
    // work in progress, and commits only that file.
    e.write("notes.txt", &notes.replace("line 1\n", "line one\n"));
    ok(&e.work, &["land", "-R", "acme/web", "--base", "main", "-m", "api edit", "notes.txt"]);
    std::fs::write(web.join("notes.txt"), notes.replace("line 18\n", "line eighteen\n")).unwrap();
    std::fs::write(web.join("README.md"), "# web\n\nwip\n").unwrap();
    std::fs::write(web.join("scratch.txt"), "untracked\n").unwrap();
    let diff: Value = serde_json::from_str(&ok(&web, &["--json", "diff"])).unwrap();
    assert_eq!(diff["files"].as_array().unwrap().len(), 2, "{diff}");
    assert!(ok(&web, &["commit", "-m", "b edit", "notes.txt"]).contains("1 file changed"));
    let status = ok(&web, &["status"]);
    assert!(status.contains("acme/web  main  1 ahead of origin/main") && status.contains(" M README.md") && status.contains("?? scratch.txt"), "{status}");
    let shown: Value = serde_json::from_str(&ok(&web, &["--json", "show"])).unwrap();
    assert_eq!((shown["message"].as_str(), shown["files"][0]["path"].as_str()), (Some("b edit"), Some("notes.txt")), "{shown}");
    let out = ok(&web, &["push"]);
    assert!(out.contains("✓ landed") && out.contains("rebased onto newer landings") && out.contains("this checkout is on it"), "{out}");
    let head_git = |e: &Env| serde_json::from_str::<Value>(&ok(&e.work, &["--json", "code", "repo", "acme/web"])).unwrap()["head_git"].as_str().unwrap().to_string();
    assert_eq!(git_in(&web, &["rev-parse", "HEAD"]), head_git(&e), "the checkout is on the landed head");
    let merged = std::fs::read_to_string(web.join("notes.txt")).unwrap();
    assert!(merged.contains("line one\n") && merged.contains("line eighteen\n"), "{merged}");
    assert_eq!(std::fs::read_to_string(web.join("README.md")).unwrap(), "# web\n\nwip\n", "uncommitted work is kept");
    assert_eq!(git_in(&web, &["status", "--porcelain"]), "M README.md\n?? scratch.txt");

    // A later landing comes in under the uncommitted work.
    e.write("notes.txt", &merged.replace("line 5\n", "line five\n"));
    ok(&e.work, &["land", "-R", "acme/web", "-m", "five", "notes.txt"]);
    let out = ok(&web, &["pull"]);
    assert!(out.contains("1 commit from roll"), "{out}");
    assert_eq!(git_in(&web, &["rev-parse", "HEAD"]), head_git(&e));
    assert_eq!(std::fs::read_to_string(web.join("README.md")).unwrap(), "# web\n\nwip\n");
    assert!(ok(&web, &["pull"]).contains("up to date"));

    // The same line changed on both sides: exit 2 with the path, and the checkout as it was.
    let now = std::fs::read_to_string(web.join("notes.txt")).unwrap();
    e.write("notes.txt", &now.replace("line 7\n", "line seven\n"));
    ok(&e.work, &["land", "-R", "acme/web", "-m", "seven", "notes.txt"]);
    std::fs::write(web.join("notes.txt"), now.replace("line 7\n", "line siete\n")).unwrap();
    ok(&web, &["commit", "-m", "siete", "notes.txt"]);
    let mine = git_in(&web, &["rev-parse", "HEAD"]);
    let out = roll(&web, &["push"]);
    assert_eq!(out.status.code(), Some(2), "{}\n{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("✗ conflict on main") && stderr(&out).contains("  notes.txt") && stderr(&out).contains("roll pull"), "{}", stderr(&out));
    assert_eq!(git_in(&web, &["rev-parse", "HEAD"]), mine);

    // The credential went to git in its environment: never into the checkout.
    let config = std::fs::read_to_string(web.join(".git/config")).unwrap();
    assert!(!config.contains(&token) && !config.to_lowercase().contains("extraheader") && !config.contains("x-access-token"), "{config}");
    // A checkout of something that isn't this roll's is refused, not guessed at.
    git_in(&web, &["remote", "set-url", "origin", "https://git.example.com/acme/web.git"]);
    let out = roll(&web, &["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("this checkout is of another roll"), "{}", stderr(&out));
}

/// Any other branch, on an open daemon: `roll commit` takes a new file with it, `roll push` opens
/// the branch's change and says where, `roll status` shows it, `roll land` lands it, and the
/// history reads from the checkout (git's) and from roll.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_opens_a_change_that_status_shows_and_land_lands() {
    let e = env(None).await;
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let out = e.at(dir, args).stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "roll {args:?} failed ({:?}):\n{}\n{}", out.status.code(), stdout(&out), stderr(&out));
        stdout(&out)
    };
    ok(&e.work, &["code", "owners", "create", "acme", "--org"]);
    ok(&e.work, &["code", "create", "acme/web"]);
    e.write("README.md", "# web\n");
    // No --base: onto the head as it is.
    ok(&e.work, &["land", "-R", "acme/web", "-m", "init", "README.md"]);
    ok(&e.work, &["clone", "acme/web", "site"]);
    let site = e.work.join("site");
    git_in(&site, &["switch", "-q", "-c", "feature/login"]);
    std::fs::create_dir_all(site.join("src")).unwrap();
    std::fs::write(site.join("src/login.ts"), "export const login = () => {};\n").unwrap();
    let out = ok(&site, &["commit", "-m", "Add login"]);
    assert!(out.contains("on feature/login · 1 file changed"), "{out}");
    assert!(ok(&site, &["status"]).contains("not on roll yet (1 commit)"));
    let err = e.at(&site, &["land"]).stdin(Stdio::null()).output().unwrap();
    assert_eq!(err.status.code(), Some(1), "nothing pushed, nothing to land");

    let out = ok(&site, &["push"]);
    assert!(out.contains("pushed feature/login") && out.contains("change #1  open") && out.contains("http://localhost:3000/acme/web/changes/1"), "{out}");
    let status = ok(&site, &["status"]);
    assert!(status.contains("acme/web  feature/login  up to date with origin/feature/login · clean") && status.contains("change #1  open"), "{status}");
    let status: Value = serde_json::from_str(&ok(&site, &["--json", "status"])).unwrap();
    assert_eq!((status["change"]["number"].as_u64(), status["change"]["branch"].as_str()), (Some(1), Some("feature/login")), "{status}");
    assert!(ok(&site, &["push"]).contains("nothing to push"));

    // A second commit revises the change; a commit roll hasn't seen stops `roll land`.
    std::fs::write(site.join("src/login.ts"), "export const login = () => true;\n").unwrap();
    ok(&site, &["commit", "-m", "tweak"]);
    let err = e.at(&site, &["land"]).stdin(Stdio::null()).output().unwrap();
    assert!(stderr(&err).contains("roll push, then roll land"), "{}", stderr(&err));
    let pushed: Value = serde_json::from_str(&ok(&site, &["--json", "push"])).unwrap();
    assert_eq!((pushed["status"].as_str(), pushed["change"]["revision"].as_u64()), (Some("pushed"), Some(2)), "{pushed}");
    assert!(ok(&site, &["land"]).contains("✓ landed"));
    assert!(ok(&site, &["status"]).contains("change #1  landed"));
    assert_eq!(e.json(&["change", "show", "acme/web#1"]).await["state"], "landed");
    assert_eq!(e.ok(&["code", "cat", "acme/web", "src/login.ts"]).await, "export const login = () => true;\n");

    // History: the checkout's is git's own; `owner/repo` reads roll.
    let log: Value = serde_json::from_str(&ok(&site, &["--json", "log", "-n", "1"])).unwrap();
    assert_eq!(log["items"][0]["message"], "tweak", "{log}");
    assert!(ok(&site, &["log", "src/login.ts"]).contains("Add login"));
    assert!(ok(&site, &["log", "acme/web", "-n", "5"]).contains("init"));
    assert!(ok(&site, &["show"]).contains("+export const login = () => true;"));
}

/// A runner whose one check, `t`, prints a line with a terminal control sequence in it (a title
/// change, as a hostile tree's test could) and exits 2.
struct Hostile;

#[async_trait::async_trait]
impl code_control::Runner for Hostile {
    async fn plan(&self, _: &code_control::model::RepoRow, _: &code_control::Tree<'_>) -> anyhow::Result<Vec<code_control::model::Check>> {
        Ok(vec![code_control::model::Check { name: "t".into(), status: code_control::model::CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None }])
    }
    async fn run(&self, _: &code_control::model::RepoRow, _: Option<&code_control::model::Change>, _: &code_control::Tree<'_>, k: &code_control::model::Check, log: &code_control::ci::RunLog) -> anyhow::Result<code_control::Ran> {
        // A run with no secret values arms its log with none before it prints.
        log.mask(&[]);
        log.write(b"compiling\n\x1b]0;pwned\x07test x ... FAILED\n");
        let check = code_control::model::Check { status: code_control::model::CheckStatus::Failure, summary: Some("failed with exit code 2".into()), ..k.clone() };
        Ok(code_control::Ran { check, timings: None, outcome: code_control::RunOutcome::Ran, warmth: None, end: Some(code_control::JobEnd::Exited(2)), runner: None, used: None })
    }
}

/// `roll code ci …`: a change's failed run listed and shown, its log printed and followed to its
/// end (the control sequence in it never reaching the terminal), run again, and what CI cost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ci_runs_show_logs_rerun_and_usage() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("roll.toml", "[checks.t]\nimage = \"busybox\"\nrun = \"true\"\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "roll.toml"]).await;
    e.write("x.txt", "x\n");
    e.ok(&["change", "create", "acme/api", "-t", "x", "--base", "main", "x.txt"]).await;
    assert!(e.fails(&["code", "ci", "init", "acme/api"], 1).await.contains("has checks already"));
    let code = e._code.clone();
    let r = code.find_repo("acme", "api").unwrap();
    let c = code.db.change_by_number(&r.id, 1).unwrap().unwrap();
    let settings = code.settings(&r).await;
    let cs = code.store.resolve(&r.id, &c.head).unwrap().unwrap();
    let job = code_control::ci::Job { repo: &r, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: &[1], rerun: None, look: false };
    // Its result goes on the change, as roll's own runner puts it there.
    code.ci_check(&job, &Hostile, &|| true, &|k| drop(code.put_check(&c, Some(&c.head), k).unwrap())).await.unwrap();
    code.set_runner(Arc::new(Hostile));

    let receipt = e.ok(&["code", "ci", "receipt", "acme/api#1"]).await;
    assert!(receipt.starts_with("1 check failed.") && receipt.contains("failed"), "{receipt}");
    assert!(e.fails(&["code", "ci", "receipt", "acme/api#1", "--wait"], 1).await.contains("a check failed"));
    let runs = e.ok(&["code", "ci", "runs", "acme/api", "--change", "1"]).await;
    assert!(runs.contains("t") && runs.contains("failure") && runs.contains("exit 2") && runs.contains("#1"), "{runs}");
    let n = e.json(&["code", "ci", "runs", "acme/api"]).await["runs"][0]["number"].as_i64().unwrap().to_string();
    let shown = e.ok(&["code", "ci", "show", "acme/api", &n]).await;
    assert!(shown.contains("exit code 2") && shown.contains("change #1"), "{shown}");
    for args in [&["code", "ci", "logs", "acme/api", &n][..], &["code", "ci", "logs", "acme/api", &n, "-f"][..]] {
        let out = e.run(args, None).await;
        assert!(out.status.success(), "{}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains("compiling\n") && text.contains("test x ... FAILED"), "{text}");
        assert!(!text.contains('\x1b') && !text.contains('\x07'), "a control sequence reached the terminal: {text:?}");
    }
    assert!(stderr(&e.run(&["code", "ci", "logs", "acme/api", &n, "-f"], None).await).contains("run ended: failure"));
    let again = e.ok(&["code", "ci", "rerun", "acme/api", &n]).await;
    assert!(again.contains("queued"), "{again}");
    assert!(e.fails(&["code", "ci", "cancel", "acme/api", &n], 1).await.contains("already ended"));
    let green = e.ok(&["code", "green", "acme/api"]).await;
    assert!(green.contains("no commit of main has passed") && green.contains("start new work from"), "{green}");
    assert_eq!(e.ok(&["code", "green", "acme/api", "--start"]).await.trim().len(), 40);
    // A second look at a change that weakens a test: the old one fails on its code.
    e.write("sum.js", "export const sum = (a, b) => a + b;\n");
    e.write("sum.test.js", "test sum\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "sum", "sum.js", "sum.test.js"]).await;
    e.write("sum.js", "export const sum = (a, b) => a - b;\n");
    e.write("sum.test.js", "test nothing\n");
    e.ok(&["change", "create", "acme/api", "-t", "weaken", "--base", "main", "sum.js", "sum.test.js"]).await;
    let looked = e.run(&["code", "ci", "look", "acme/api#2", "--old-tests", "--wait"], None).await;
    assert!(!looked.status.success() && stdout(&looked).contains("old tests:"), "{} {}", stdout(&looked), stderr(&looked));
    let receipt = e.ok(&["code", "ci", "receipt", "acme/api#2"]).await;
    assert!(receipt.contains("test edited: sum.test.js") && receipt.contains("old tests:"), "{receipt}");
    assert!(e.ok(&["code", "ci", "estimate", "acme/api"]).await.contains("needs one passing run"));
    // Checks for a repo without any: printed, then opened as a change.
    e.ok(&["code", "create", "acme/web"]).await;
    e.write("package.json", r#"{"scripts": {"test": "node --test"}}"#);
    e.ok(&["land", "-R", "acme/web", "--base", "main", "-m", "init", "package.json"]).await;
    let toml = e.ok(&["code", "ci", "init", "acme/web"]).await;
    assert!(toml.contains("[checks.") && toml.contains("npm"), "{toml}");
    assert!(e.ok(&["code", "ci", "init", "acme/web", "--open"]).await.contains("opened change #1"));
    let usage = e.json(&["code", "ci", "usage", "acme"]).await;
    assert_eq!(usage["owner"], "acme");
    assert!(e.ok(&["code", "ci", "usage", "acme/api"]).await.contains("acme"));
}

/// `roll ci runner …` (docs/code/ci-runners.md): a runner registered and enabled from the CLI,
/// the real `roll ci runner up` (its fake engine: nothing runs) taking a change's check from a
/// live API through roll's real runner, then disabled and revoked, which stops `up` for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_runner_commands_and_up() {
    let e = env(None).await;
    e.ok(&["code", "owners", "create", "acme", "--org"]).await;
    e.ok(&["code", "create", "acme/api"]).await;
    e.write("roll.toml", "[checks.t]\nimage = \"busybox\"\nrun = \"echo built by $CI\"\n");
    e.ok(&["land", "-R", "acme/api", "--base", "main", "-m", "init", "roll.toml"]).await;
    let reg = e.json(&["ci", "runner", "add", "acme", "box"]).await;
    let token = reg["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("rlci_"), "{reg}");
    assert!(e.ok(&["ci", "runner", "add", "acme", "box2"]).await.contains("shown once"));
    e.write("runner.token", &format!("{token}\n"));
    assert!(e.ok(&["code", "ci", "runner", "enable", "acme/api", "box"]).await.contains("no secrets environments"));
    assert!(e.ok(&["ci", "runner", "fallback", "acme/api", "off"]).await.contains("fallback to roll's own runner: off"));
    assert!(e.ok(&["ci", "runner", "show", "acme/api"]).await.contains("box"));
    // GitHub Actions on roll's machines: this server has none, and says so.
    assert!(e.ok(&["ci", "actions", "acme"]).await.contains("not available: this server has no machines"));
    assert_eq!(e.json(&["ci", "actions", "acme"]).await["available"], false);
    let status = e.ok(&["ci", "runner", "status", "--token-file", "runner.token"]).await;
    assert!(status.contains("runner box") && status.contains("of acme"), "{status}");
    let state = e._dir.path().join("runner-state");
    let mut up = e.cmd(&["ci", "runner", "up", "--token-file", "runner.token", "--state", state.to_str().unwrap()]).env("ROLL_CI_RUNNER_FAKE", "1").stderr(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let mut online = false;
    for _ in 0..100 {
        if e.ok(&["ci", "runner", "list", "acme"]).await.lines().any(|l| l.starts_with("box ") && l.contains("online")) {
            online = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(online, "`roll ci runner up` never came online");
    e.write("x.txt", "x\n");
    e.ok(&["change", "create", "acme/api", "-t", "x", "--base", "main", "x.txt"]).await;
    let code = e._code.clone();
    let r = code.find_repo("acme", "api").unwrap();
    let c = code.db.change_by_number(&r.id, 1).unwrap().unwrap();
    let settings = code.settings(&r).await;
    let cs = code.store.resolve(&r.id, &c.head).unwrap().unwrap();
    let job = code_control::ci::Job { repo: &r, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: &[1], rerun: None, look: false };
    // roll's own runner here would need Docker: the check goes to the runner instead.
    let runner = code_preview::CheckRunner::new(Arc::new(code_preview::docker::Docker), 1);
    let checks = code.ci_check(&job, &runner, &|| true, &|_| {}).await.unwrap();
    let k = checks.iter().find(|k| k.name == "t").unwrap();
    assert_eq!(k.status, code_control::model::CheckStatus::Success, "{k:?}");
    let n = k.decision.as_ref().unwrap().run.unwrap().to_string();
    let shown = e.ok(&["ci", "show", "acme/api", &n]).await;
    assert!(shown.contains("runner    box") && shown.contains("nothing:"), "{shown}");
    assert!(e.ok(&["ci", "logs", "acme/api", &n]).await.contains("built by true"));
    assert!(e.ok(&["ci", "runner", "disable", "acme/api", "box"]).await.contains("no longer go to box"));
    assert!(e.ok(&["ci", "runner", "revoke", "acme", "box"]).await.contains("revoked runner box"));
    let ended = tokio::task::spawn_blocking(move || {
        let status = up.wait().unwrap();
        let mut err = String::new();
        std::io::Read::read_to_string(&mut up.stderr.take().unwrap(), &mut err).unwrap();
        (status, err)
    });
    let (status, err) = tokio::time::timeout(std::time::Duration::from_secs(30), ended).await.expect("`up` stops once revoked").unwrap();
    assert!(!status.success() && err.contains("refused this runner's token"), "{status:?}: {err}");
    assert!(e.fails(&["ci", "runner", "status", "--token-file", "runner.token"], 1).await.contains("refuses this token"));
}
