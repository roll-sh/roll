//! Checks and previews against real Docker: checks on a change, a preview reached through the
//! host router, post-merge checks opening and closing a `broken-main` work item, the preview
//! going away when its change lands, and the blessed state (docs/code/ci.md): what a job writes,
//! what's promoted, and what never is. Skipped when `docker info` fails, unless
//! `ROLL_CODE_DOCKER_REQUIRED` is set.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use code_control::model::{CheckStatus, OwnerKind, RepoRow};
use code_control::{About, Caller, Cause, Code, Config, RunOutcome, Runner, Stage, Tree};
use code_preview::engine::Engine;
use code_preview::pool::Size;
use code_preview::pool::docker::DockerBackend;
use code_preview::{CheckRunner, Pool, PoolConfig, PreviewConfig, Previews, docker, route};
use code_store::ChangesetId;
use pg_storage::{Objects, StorageConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

const IMAGE: &str = "busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

/// Starting the service removes leftover containers: the tests take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct App {
    code: Arc<Code>,
    router: axum::Router,
    _dir: tempfile::TempDir,
}

impl App {
    async fn send(&self, method: &str, path: &str, host: Option<&str>, body: Option<Value>) -> (StatusCode, Vec<u8>) {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(h) = host {
            b = b.header("host", h);
        }
        let req = match body {
            Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        (status, axum::body::to_bytes(resp.into_body(), 16 << 20).await.unwrap().to_vec())
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (s, b) = self.send(method, path, None, body).await;
        let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    }

    async fn until(&self, what: &str, secs: u64, mut f: impl AsyncFnMut(&App) -> Option<Value>) -> Value {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(v) = f(self).await {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

async fn app() -> App {
    app_with(|_| {}).await
}

async fn app_with(f: impl FnOnce(&mut Config)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let mut config = Config::local(dir.path().to_path_buf());
    f(&mut config);
    let code = Code::open(config, objects).unwrap();
    let previews = Previews::new(PreviewConfig::default(), None, Arc::new(docker::Docker));
    code_preview::start(&code, Arc::new(CheckRunner::new(Arc::new(docker::Docker), 2)), previews.clone());
    let router = code_control::api::router(code.clone()).layer(axum::middleware::from_fn_with_state(previews, route));
    App { code, router, _dir: dir }
}

fn roll_toml(extra: &str) -> String {
    format!(
        "[checks.readme]\nimage = \"{IMAGE}\"\nrun = \"test -f README.md\"\ntimeout = 120\n{extra}\n\
         [preview]\nimage = \"{IMAGE}\"\nrun = \"httpd -f -p $PORT -h /app\"\nport = 8080\nmemory = 128\n"
    )
}

/// Docker tests skip without Docker, unless `ROLL_CODE_DOCKER_REQUIRED` is set (`pnpm test:code`).
/// Check containers still around, after waiting up to `secs` for them to go. A test that ends
/// mid-check leaves its `docker` child running for a moment; the containers remove themselves.
async fn check_containers_after(secs: u64) -> String {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let ids = docker::docker(&["ps", "-aq", "--filter", "label=sh.roll.code=check"]).await.unwrap();
        if ids.is_empty() || Instant::now() > deadline {
            return ids;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn docker_or_skip() -> bool {
    if docker::available().await {
        return true;
    }
    assert!(std::env::var_os("ROLL_CODE_DOCKER_REQUIRED").is_none(), "docker isn't available");
    eprintln!("skipping: docker isn't available");
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn runner_reports_success_failure_and_timeouts() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    // Checks a previous test's runtime abandoned mid-run (it ended under them) aren't ours.
    docker::remove_leftovers("check").await;
    check_containers_after(60).await;
    let toml = format!(
        "[checks.ok]\nimage = \"{IMAGE}\"\nrun = \"test -f README.md && echo fine\"\n\
         [checks.bad]\nimage = \"{IMAGE}\"\nrun = \"echo boom >&2; exit 3\"\n\
         [checks.slow]\nimage = \"{IMAGE}\"\nrun = \"sleep 30\"\ntimeout = 2\n\
         [checks.noimage]\nimage = \"Not-A-Reference:1\"\nrun = \"true\"\n"
    );
    let s = store(json!({ "README.md": { "content": "# hi\n" }, "roll.toml": { "content": toml } })).await;
    let tree = s.tree();
    let runner = CheckRunner::new(Arc::new(docker::Docker), 3);
    let plan = runner.plan(&s.repo, &tree).await.unwrap();
    assert_eq!(plan.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["bad", "noimage", "ok", "slow"]);
    assert!(plan.iter().all(|k| k.status == CheckStatus::Queued));
    let log = code_control::ci::RunLog::discard();
    let (bad, noimage, ok, slow) = tokio::join!(
        runner.run(&s.repo, None, &tree, &plan[0], &log),
        runner.run(&s.repo, None, &tree, &plan[1], &log),
        runner.run(&s.repo, None, &tree, &plan[2], &log),
        runner.run(&s.repo, None, &tree, &plan[3], &log),
    );
    let (bad, noimage, ok, slow) = (bad.unwrap(), noimage.unwrap(), ok.unwrap(), slow.unwrap());
    assert_eq!(ok.check.status, CheckStatus::Success, "{:?}", ok.check.summary);
    assert!(ok.check.summary.as_deref().unwrap().contains("fine"));
    assert_eq!((bad.check.status, bad.outcome), (CheckStatus::Failure, RunOutcome::Ran));
    let summary = bad.check.summary.unwrap();
    assert!(summary.contains("exit code 3") && summary.contains("boom"), "{summary}");
    assert_eq!((slow.check.status, slow.outcome), (CheckStatus::Failure, RunOutcome::Ran));
    assert!(slow.check.summary.unwrap().contains("timed out"));
    // Docker refuses the image itself (no registry asked): the table's, never an exit code.
    assert_eq!(noimage.outcome, RunOutcome::CouldntRun { cause: Cause::Spec, about: Some(About::Image) }, "{:?}", noimage.check.summary);
    assert!(noimage.check.summary.unwrap().starts_with("this check can't run: pulling Not-A-Reference:1"));
    // Nothing is left behind.
    assert_eq!(check_containers_after(30).await, "");

    let s = store(json!({ "roll.toml": { "content": "[checks.x]\nimage = \"a\"\n" } })).await;
    let plan = runner.plan(&s.repo, &s.tree()).await.unwrap();
    assert_eq!((plan.len(), plan[0].name.as_str(), plan[0].status), (1, "roll.toml", CheckStatus::Failure));
}

// ── helpers ──

/// An answer still on its way when the preview's node stops: the repository moves at once, the
/// container, which cuts what it sends when it's stopped, runs on until the answer is sent, and
/// the node leaves the cluster after that.
#[tokio::test(flavor = "multi_thread")]
async fn a_preview_that_moves_ends_the_answer_it_was_sending() {
    use futures::StreamExt;
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let a = app_with(|c| {
        let mut cluster = roll_cluster::ClusterConfig::for_tests("a", "http://127.0.0.1:9", "0123456789abcdef0123");
        cluster.handoff_timeout = Duration::from_secs(30);
        c.cluster = Some(cluster);
        c.cluster_backend = code_control::ClusterBackend::Memory(roll_cluster::MemoryStore::new());
        c.cluster_single_host = true;
    })
    .await;
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" }))).await;
    // Half of its answer, and the other half five seconds later.
    let slow = r#"mkdir -p /tmp/w/cgi-bin; printf '#!/bin/sh\necho "Content-Length: 10"; echo; printf first; sleep 5; printf " last"\n' > /tmp/w/cgi-bin/slow; chmod +x /tmp/w/cgi-bin/slow; echo up > /tmp/w/up; httpd -f -p $PORT -h /tmp/w"#;
    let toml = format!("[preview]\nimage = \"{IMAGE}\"\nrun = '''{slow}'''\nport = 8080\nmemory = 128\n");
    let init = a.ok("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml } } }))).await;
    let c = a.ok("POST", "/v1/code/repos/acme/web/changes", Some(json!({ "title": "t", "base": init["changeset"], "message": "t", "files": { "a": { "content": "a" } } }))).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/code/changes/{id}");
    let c = a.until("the preview", 30, async |a| Some(a.ok("GET", &path, None).await).filter(|c| !c["preview"].is_null())).await;
    let host = c["preview"]["url"].as_str().unwrap().trim_start_matches("http://").to_string();
    a.until("the preview to answer", 240, async |a| {
        let (s, b) = a.send("GET", "/up", Some(&host), None).await;
        (s == StatusCode::OK && b == b"up\n").then_some(Value::Null)
    })
    .await;

    let r = a.router.clone().oneshot(Request::get("/cgi-bin/slow").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let mut pieces = r.into_body().into_data_stream();
    let mut got = pieces.next().await.unwrap().unwrap().to_vec();
    assert_eq!(got, b"first");
    let node = a.code.cluster().unwrap().clone();
    let repo = c["repo_id"].as_str().map(str::to_string).unwrap_or_else(|| a.code.change_or_404(&id).unwrap().repo_id);
    assert!(node.owns(&repo));
    let began = Instant::now();
    let drain = tokio::spawn({
        let node = node.clone();
        async move { node.drain(Duration::from_secs(30)).await }
    });
    while node.owns(&repo) {
        assert!(began.elapsed() < Duration::from_secs(4), "the repository moves at once");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    while let Some(piece) = pieces.next().await {
        got.extend_from_slice(&piece.expect("the answer goes on"));
    }
    assert_eq!(String::from_utf8_lossy(&got), "first last");
    let name = format!("roll-preview-{}", id.replace('_', "-"));
    a.until("the container to stop once it's sent", 15, async |_| (!docker::running(&name).await).then_some(Value::Null)).await;
    let network = format!("roll-previews-open-{id}");
    a.until("its network to go", 15, async |_| {
        let there = tokio::process::Command::new("docker").args(["network", "inspect", &network]).output().await.unwrap();
        (!there.status.success()).then_some(Value::Null)
    })
    .await;
    drain.await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(25), "well before a handoff's time is up: {:?}", began.elapsed());
}

/// roll code alone (no checks or previews following it), for driving a runner by hand.
fn bare() -> (Arc<Code>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    (Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap(), dir)
}

/// A new repo `acme/<name>` with `files` on main: the repo and its head.
async fn landed(code: &Arc<Code>, name: &str, files: Value) -> (RepoRow, ChangesetId) {
    let _ = code.create_owner(&Caller::Admin, "acme", OwnerKind::Org, None);
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": name })).await.unwrap();
    let l = code.land_api(&repo, &Caller::Admin, &serde_json::from_value(json!({ "message": "init", "files": files })).unwrap(), None, false).await.unwrap();
    let cs = code.store.resolve_or_404(&repo.id, l["changeset"].as_str().unwrap()).unwrap();
    (repo, cs)
}

/// `files` landed on `base`: the new head.
async fn land(code: &Arc<Code>, repo: &RepoRow, base: &ChangesetId, files: Value) -> ChangesetId {
    let w = json!({ "message": "more", "base": code_control::cs_id(base), "files": files });
    let l = code.land_api(repo, &Caller::Admin, &serde_json::from_value(w).unwrap(), None, false).await.unwrap();
    code.store.resolve_or_404(&repo.id, l["changeset"].as_str().unwrap()).unwrap()
}

async fn run(runner: &CheckRunner, repo: &RepoRow, tree: &Tree<'_>, name: &str) -> code_control::model::Check {
    runner.run(repo, None, tree, &code_preview::runner::queued(name), &code_control::ci::RunLog::discard()).await.unwrap().check
}

fn summary(k: &code_control::model::Check) -> &str {
    k.summary.as_deref().unwrap_or_default()
}

/// acme/web in a store of its own with `files` landed.
struct Stored {
    code: Arc<Code>,
    repo: RepoRow,
    cs: code_store::ChangesetId,
    _dir: tempfile::TempDir,
}

impl Stored {
    fn tree(&self) -> Tree<'_> {
        Tree { code: &self.code, repo: &self.repo.id, cs: self.cs, stage: Stage::Change, trusted: true }
    }
}

async fn store(files: Value) -> Stored {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
    code.create_owner(&Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    code.land_api(&repo, &Caller::Admin, &serde_json::from_value(json!({ "message": "init", "files": files })).unwrap(), None, false).await.unwrap();
    let cs = code.head(&repo).unwrap().unwrap();
    Stored { code, repo, cs, _dir: dir }
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_previews_and_post_merge() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let a = app().await;
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" }))).await;
    let p = "/v1/code/repos/acme/web";
    let init = a
        .ok(
            "POST",
            &format!("{p}/land"),
            Some(json!({ "message": "init", "files": {
                "README.md": { "content": "# web\n" },
                "index.html": { "content": "hello preview\n" },
                "roll.toml": { "content": roll_toml("") },
            } })),
        )
        .await;
    let base = init["changeset"].as_str().unwrap().to_string();

    // A change that adds a failing check: checks run on its head.
    let c = a
        .ok(
            "POST",
            &format!("{p}/changes"),
            Some(json!({ "title": "Add a check", "base": base, "message": "add boom", "files": {
                "roll.toml": { "content": roll_toml(&format!("[checks.boom]\nimage = \"{IMAGE}\"\nrun = \"echo boom >&2; exit 3\"\n")) },
                "index.html": { "content": "hello from the change\n" },
            } })),
        )
        .await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/code/changes/{id}");
    let c = a
        .until("the change's checks", 240, async |a| {
            let c = a.ok("GET", &path, None).await;
            let checks = c["checks"].as_array().unwrap();
            (checks.len() == 2 && checks.iter().all(|k| ["success", "failure"].contains(&k["status"].as_str().unwrap()))).then_some(c)
        })
        .await;
    let checks = c["checks"].as_array().unwrap();
    let get = |n: &str| checks.iter().find(|k| k["name"] == n).unwrap();
    assert_eq!(get("readme")["status"], "success", "{}", get("readme"));
    assert_eq!(get("boom")["status"], "failure");
    assert_eq!(get("boom")["source"], "runner");
    assert!(get("boom")["summary"].as_str().unwrap().contains("boom"));

    // `[preview]` gives every change a preview that sleeps until visited.
    let c = a.until("the preview", 30, async |a| Some(a.ok("GET", &path, None).await).filter(|c| !c["preview"].is_null())).await;
    assert_eq!(c["preview"]["state"], "sleeping", "{}", c["preview"]);
    let url = c["preview"]["url"].as_str().unwrap();
    let host = url.trim_start_matches("http://").to_string();
    assert!(host.starts_with("chg-") && host.ends_with(".preview.localhost"), "{host}");

    // Visiting it starts the container and proxies to it.
    let body = a
        .until("the preview to answer", 240, async |a| {
            let (s, b) = a.send("GET", "/index.html", Some(&host), None).await;
            (s == StatusCode::OK).then(|| Value::String(String::from_utf8_lossy(&b).into()))
        })
        .await;
    assert_eq!(body, "hello from the change\n");
    let c = a.ok("GET", &path, None).await;
    assert_eq!(c["preview"]["state"], "running");
    let (s, _) = a.send("GET", "/", Some("chg-nope.preview.localhost"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Other hosts still reach the API.
    let (s, _) = a.send("GET", "/v1/code", Some("127.0.0.1:7070"), None).await;
    assert_eq!(s, StatusCode::OK);

    // Landing it breaks main: one P0 broken-main item, and the preview goes away.
    a.ok("POST", &format!("{path}/land"), None).await;
    let w = a
        .until("a broken-main work item", 240, async |a| {
            let items = a.ok("GET", &format!("{p}/work?label=broken-main"), None).await;
            items.as_array().unwrap().first().cloned()
        })
        .await;
    assert_eq!(w["priority"], 0);
    assert_eq!(w["state"], "open");
    assert!(w["title"].as_str().unwrap().contains("boom"), "{}", w["title"]);
    assert!(w["body"].as_str().unwrap().contains("boom"));
    let c = a.until("the preview to go", 60, async |a| Some(a.ok("GET", &path, None).await).filter(|c| c["preview"].is_null())).await;
    assert_eq!(c["state"], "landed");
    let name = format!("roll-preview-{}", id.replace('_', "-"));
    a.until("the preview container to stop", 30, async |_| (!docker::running(&name).await).then_some(Value::Null)).await;

    // A fix closes the item.
    let head = a.ok("GET", p, None).await["head"].as_str().unwrap().to_string();
    a.ok("POST", &format!("{p}/land"), Some(json!({ "base": head, "message": "fix", "files": { "roll.toml": { "content": roll_toml("") } } }))).await;
    let w = a
        .until("the item to close", 240, async |a| {
            let w = a.ok("GET", &format!("/v1/code/work/{}", w["id"].as_str().unwrap()), None).await;
            (w["state"] == "done").then_some(w)
        })
        .await;
    assert!(w["body"].as_str().unwrap().contains("Checks pass again"));
    // Only one item was ever opened.
    let items = a.ok("GET", &format!("{p}/work?label=broken-main"), None).await;
    assert_eq!(items.as_array().unwrap().len(), 1);
    // Let checks still running (a bisection, the last post-merge run) finish before the runtime
    // goes away under them, so they don't outlive the test as stray containers.
    check_containers_after(120).await;
    drop(a.code);
    docker::remove_leftovers("check").await;
}

// ── the blessed state (docs/code/ci.md) ──

/// A pool on a store and helper of its own (`roll-ci-test-…`), removed with everything it made
/// when the test ends, passed or not.
struct Ci {
    pool: Arc<Pool>,
    runner: CheckRunner,
    prefix: String,
}

impl Drop for Ci {
    fn drop(&mut self) {
        use std::process::Command;
        let filter = format!("label=sh.roll.code.ci={}", self.prefix);
        if let Ok(o) = Command::new("docker").args(["ps", "-aq", "--filter", &filter]).output() {
            for id in String::from_utf8_lossy(&o.stdout).split_whitespace() {
                let _ = Command::new("docker").args(["rm", "-fv", id]).output();
            }
        }
        if let Ok(o) = Command::new("docker").args(["volume", "ls", "-q", "--filter", &filter]).output() {
            for v in String::from_utf8_lossy(&o.stdout).split_whitespace() {
                let _ = Command::new("docker").args(["volume", "rm", "-f", v]).output();
            }
        }
    }
}

fn ci() -> Ci {
    ci_with(|_| {})
}

fn ci_with(tune: impl FnOnce(&mut PoolConfig)) -> Ci {
    let prefix = format!("roll-ci-test-{}", docker::random_suffix());
    let mut config = PoolConfig { node: Size { millicpus: 4000, memory_mb: 8192 }, disk_mb: 20 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000, watch: true };
    tune(&mut config);
    let pool = Pool::new(DockerBackend::with_prefix(Engine::local().expect("a local Docker socket"), &prefix), config);
    Ci { runner: CheckRunner::pooled(Arc::new(docker::Docker), pool.clone()), pool, prefix }
}

/// What every run of check `t` does: list what it finds (each file's first bytes, and the
/// cache), then write everywhere a job can: a tracked file edited and one deleted, a tracked
/// directory removed and made again with a stray in it, an untracked file, an ignored output
/// and a cache entry.
const LOOK_AND_WRITE: &str = "find . \\( -type f -o -type l \\) | sort | while read -r f; do echo \"$f=$(head -c 24 \"$f\" | tr '\\n' ' ')\"; done
for f in /roll-cache/*; do [ -e \"$f\" ] && echo \"cache:$f\"; done
echo \"modes:$(stat -c %a docs) $(stat -c %a src)\"
echo edited > README.md
chmod 000 docs
echo planted > planted.txt
mkdir -p out && echo poison > out/x
rm -f docs/a.md
rm -rf src && mkdir src && echo stray > src/stray.txt
mkdir -p /roll-cache; echo c > /roll-cache/c
";

fn files() -> serde_json::Map<String, Value> {
    let mut f = serde_json::Map::new();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n[checks.bad]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh; exit 1\"\n");
    for (p, c) in [("roll.toml", toml.as_str()), ("ci.sh", LOOK_AND_WRITE), (".gitignore", "out/\n"), ("README.md", "# hi\n"), ("docs/a.md", "a\n"), ("src/m.rs", "m\n"), ("src/n/deep.rs", "deep\n")] {
        f.insert(p.into(), json!({ "content": c }));
    }
    f
}

/// The lines a run of `t` prints about a tree of `tracked` (path → content), plus `extra`.
fn clean(tracked: &serde_json::Map<String, Value>, extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = tracked
        .iter()
        .filter_map(|(p, c)| c["content"].as_str().map(|c| format!("./{p}={}", String::from_utf8_lossy(&c.as_bytes()[..c.len().min(24)]).replace('\n', " ").trim_end())))
        .chain(extra.iter().map(|s| s.to_string()))
        .chain(["modes:755 755".to_string()])
        .collect();
    v.sort();
    v
}

/// What a run printed, sorted.
fn seen(k: &code_control::model::Check) -> Vec<String> {
    let mut v: Vec<String> = summary(k).split_once("\n\n").map_or("", |(_, log)| log).lines().map(|l| l.trim_end().to_string()).collect();
    v.sort();
    v
}

/// Run layers (and their volumes) still on the node: none once runs and promotions are done.
async fn runs_left(c: &Ci) -> String {
    let filter = format!("label=sh.roll.code.ci={}", c.prefix);
    let vols = docker::docker(&["volume", "ls", "-q", "--filter", &filter]).await.unwrap();
    let helper = format!("{}-helper-2", c.prefix);
    let dirs = docker::docker(&["exec", &helper, "ls", "/s/runs"]).await.unwrap_or_default();
    format!("{}{dirs}", vols.lines().filter(|v| v.contains("-run-")).collect::<Vec<_>>().join(" "))
}

async fn run_at(c: &Ci, code: &Arc<Code>, repo: &RepoRow, cs: ChangesetId, stage: Stage, trusted: bool, name: &str) -> code_control::model::Check {
    run(&c.runner, repo, &Tree { code, repo: &repo.id, cs, stage, trusted }, name).await
}

const OUTPUTS: [&str; 2] = ["./out/x=poison", "cache:/roll-cache/c"];

#[tokio::test(flavor = "multi_thread")]
async fn a_jobs_writes_never_reach_another_run() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let mut tree = files();
    let (repo, cs0) = landed(&code, "invisible", Value::Object(tree.clone())).await;
    let c = ci();
    // Runs of a change, twice, then of another change: each sees only its own tree.
    for _ in 0..2 {
        let k = run_at(&c, &code, &repo, cs0, Stage::Change, true, "t").await;
        assert_eq!(k.status, CheckStatus::Success, "{}", summary(&k));
        assert!(summary(&k).contains(", warm, "), "{}", summary(&k));
        assert_eq!(seen(&k), clean(&tree, &[]), "{}", summary(&k));
    }
    let cs1 = land(&code, &repo, &cs0, json!({ "docs/b.md": { "content": "b\n" } })).await;
    tree.insert("docs/b.md".into(), json!({ "content": "b\n" }));
    let k = run_at(&c, &code, &repo, cs1, Stage::Change, true, "t").await;
    assert_eq!(seen(&k), clean(&tree, &[]), "{}", summary(&k));
    assert_eq!(c.pool.counts().promoted, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landed_runs_outputs_reach_the_next_run_of_main() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let mut tree = files();
    let (repo, cs0) = landed(&code, "promoted", Value::Object(tree.clone())).await;
    let c = ci();
    let first = run_at(&c, &code, &repo, cs0, Stage::Landing, true, "t").await;
    assert_eq!(seen(&first), clean(&tree, &[]), "{}", summary(&first));
    c.pool.settled().await;
    assert_eq!(c.pool.counts().promoted, 1);
    // The outputs and the cache are there; every tracked file is the head's again (edited,
    // deleted, a directory made again), and nothing untracked the rules don't cover is.
    let again = run_at(&c, &code, &repo, cs0, Stage::Landing, true, "t").await;
    assert_eq!(seen(&again), clean(&tree, &OUTPUTS), "{}", summary(&again));
    c.pool.settled().await;
    // The next head: a change's run sees its tree exactly, over the outputs.
    let cs1 = land(&code, &repo, &cs0, json!({ "README.md": { "content": "# two\n" }, "docs/b.md": { "content": "b\n" }, "src/m.rs": { "delete": true } })).await;
    tree.insert("README.md".into(), json!({ "content": "# two\n" }));
    tree.insert("docs/b.md".into(), json!({ "content": "b\n" }));
    tree.remove("src/m.rs");
    let change = run_at(&c, &code, &repo, cs1, Stage::Change, true, "t").await;
    assert_eq!(seen(&change), clean(&tree, &OUTPUTS), "{}", summary(&change));
    let landing = run_at(&c, &code, &repo, cs1, Stage::Landing, true, "t").await;
    assert_eq!(landing.status, CheckStatus::Success, "{}", summary(&landing));
    c.pool.settled().await;
    let after = run_at(&c, &code, &repo, cs1, Stage::Change, true, "t").await;
    assert_eq!(seen(&after), clean(&tree, &OUTPUTS), "{}", summary(&after));
    assert!(summary(&after).contains("warm, nothing to write"), "{}", summary(&after));
    assert_eq!(c.pool.counts().promoted, 3);
    c.pool.settled().await;
    assert_eq!(runs_left(&c).await, "", "every run's layer is gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_or_superseded_run_promotes_nothing() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let mut tree = files();
    tree.insert("slow.sh".into(), json!({ "content": "sleep 3; sh ci.sh" }));
    let toml = format!("[checks.bad]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh; exit 1\"\n[checks.slow]\nimage = \"{IMAGE}\"\nrun = \"sh slow.sh\"\n");
    tree.insert("roll.toml".into(), json!({ "content": toml }));
    let (repo, cs0) = landed(&code, "nothing", Value::Object(tree.clone())).await;
    let c = ci();
    // A landed tree's run that failed.
    let k = run_at(&c, &code, &repo, cs0, Stage::Landing, true, "bad").await;
    assert_eq!(k.status, CheckStatus::Failure);
    c.pool.settled().await;
    let k = run_at(&c, &code, &repo, cs0, Stage::Landing, true, "bad").await;
    assert_eq!(seen(&k), clean(&tree, &[]), "{}", summary(&k));
    // A queue batch's run that passed, but something else landed while it ran.
    let change = code.create_change(&repo, &Caller::Admin, &json!({ "title": "b", "message": "b", "files": { "docs/b.md": { "content": "b\n" } } }), None).await.unwrap();
    let batch = code.store.resolve_or_404(&repo.id, &change.head).unwrap();
    let running = format!("label=sh.roll.code.ci={}", c.prefix);
    let other = async {
        while docker::docker(&["ps", "-q", "--filter", &running, "--filter", "label=sh.roll.code=check"]).await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        land(&code, &repo, &cs0, json!({ "docs/c.md": { "content": "c\n" } })).await
    };
    let (k, cs2) = tokio::join!(run_at(&c, &code, &repo, batch, Stage::Landing, true, "slow"), other);
    assert_eq!(k.status, CheckStatus::Success, "{}", summary(&k));
    c.pool.settled().await;
    assert_eq!(c.pool.counts().promoted, 0);
    let k = run_at(&c, &code, &repo, cs2, Stage::Change, true, "slow").await;
    assert!(!seen(&k).iter().any(|l| OUTPUTS.contains(&l.as_str())), "{}", summary(&k));
    assert_eq!(c.pool.counts().passed_over, 1, "{:?}", c.pool.counts());
    assert_eq!(runs_left(&c).await, "", "every run's layer is gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jobs_background_process_is_gone_with_its_container() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!(
        "[checks.left]\nimage = \"{IMAGE}\"\nrun = \"(sleep 2345678 &); nohup sleep 2345679 >/dev/null 2>&1 & echo started\"\n\
         [checks.hang]\nimage = \"{IMAGE}\"\nrun = \"sleep 2345680\"\ntimeout = 2\n"
    );
    let (repo, cs) = landed(&code, "background", json!({ "roll.toml": { "content": toml } })).await;
    let c = ci();
    let (left, hang) = tokio::join!(run_at(&c, &code, &repo, cs, Stage::Change, true, "left"), run_at(&c, &code, &repo, cs, Stage::Change, true, "hang"));
    assert_eq!(left.status, CheckStatus::Success, "{}", summary(&left));
    assert!(summary(&hang).starts_with("timed out after 2.0s"), "{}", summary(&hang));
    // The host sees every container's processes: none of them is left.
    let ps = std::process::Command::new("ps").args(["-eo", "args"]).output().unwrap();
    let ps = String::from_utf8_lossy(&ps.stdout);
    assert!(!ps.lines().any(|l| l.starts_with("sleep 234567")), "{ps}");
    let running = format!("label=sh.roll.code.ci={}", c.prefix);
    assert_eq!(docker::docker(&["ps", "-aq", "--filter", &running, "--filter", "label=sh.roll.code=check"]).await.unwrap(), "");
}

/// A preview's `build` kept as an image (roll previews' build once): a container made from it
/// holds the tree and what the build wrote with nothing copied in, and the image keeps none of the
/// values the build was given (each variable back to the base image's value, or blank).
/// An image that's only on this host (that kept build, by its name or any other) is never one a
/// job's `image` runs: an image runs once it was pulled with no login.
/// Kept as one its project's previews share, it's another image, named and labelled for its key.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_build_holds_its_outputs_and_none_of_its_values() {
    use code_preview::Isolation;
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("src.txt"), "source\n").unwrap();
    let id = docker::random_suffix();
    let (build, run) = (format!("roll-check-kept-{id}"), format!("roll-check-from-{id}"));
    let of = code_preview::BuildRef::own(&format!("test-{id}"), "web", "r1");
    let image = docker::build_image(&of);
    assert_eq!(image, format!("roll-previews-build-test-{id}-web:r1"));
    // As a preview's containers are: on a network of its own.
    let preview = format!("roll-test-{id}-kept");
    let net = docker::Docker.network(&preview, false).await.unwrap();
    let job = |name: &str, run: &str, env: Vec<(String, String)>| code_preview::Job {
        kind: code_preview::Kind::Check,
        name: name.to_string(),
        image: IMAGE.to_string(),
        run: run.to_string(),
        env,
        memory_mb: 128,
        cpus: 0.5,
        port: None,
        change: None,
        deadline: Duration::from_secs(60),
        cache: None,
        network: net.clone(),
        hardened: false,
        disk_bytes: None,
        keep: name == build,
        own_image: false,
        watch: None,
    };
    let given = vec![("SECRET_TOKEN".to_string(), "s3cr3t-kept-build".to_string()), ("PATH".to_string(), "/roll-extra:/bin:/usr/bin".to_string())];
    let docker = docker::Docker;
    docker.prepare(&job(&build, "cat src.txt > out.txt && [ \"$SECRET_TOKEN\" = s3cr3t-kept-build ] && echo saw >> out.txt", given), tree.path()).await.unwrap();
    assert_eq!(docker.attach(&build, Arc::new(parking_lot::Mutex::new(docker::Tail::new(4096)))).await.unwrap(), 0);
    docker.keep_build(&build, &of).await.unwrap();
    assert!(docker.has_build(&of).await);
    // Kept for its project's previews instead (`build_env = "project"`): an image named for its
    // key, whole, and labelled as its project's and the repo's own code's, never as a preview's.
    let key = format!("{id}5f0c2a9d41b7e3886a0d5f0c2a9d41b7");
    let shared = code_preview::BuildRef { shared: Some(key.clone()), ..code_preview::BuildRef::own("prj_1", "web", "r1") };
    let shared_image = docker::build_image(&shared);
    assert_eq!(shared_image, format!("roll-previews-build-shared-{key}-web:r1"));
    assert!(!docker.has_build(&shared).await, "a preview's own build isn't its project's");
    docker.keep_build(&build, &shared).await.unwrap();
    let labels = docker::docker(&["image", "inspect", "--format", "{{json .Config.Env}} [{{index .Config.Labels \"sh.roll.code.change\"}}] {{index .Config.Labels \"sh.roll.code.project\"}} {{index .Config.Labels \"sh.roll.code.shared\"}} {{index .Config.Labels \"sh.roll.code.trust\"}}", &shared_image]).await.unwrap();
    assert!(!labels.contains("s3cr3t") && labels.ends_with(&format!(" [] prj_1 {key} repo")), "{labels}");
    assert!(docker.has_build(&shared).await && docker.remove_build(&shared_image).await);
    docker.remove(&build).await;
    // An image that's only on this host is never a tenant's to run: not another preview's kept
    // build by its name, nor any other name no registry gives out with no login.
    let local = format!("rolltest-local-{id}:1");
    docker::docker(&["tag", &image, &local]).await.unwrap();
    for (theirs, why) in [(image.as_str(), "one of roll's own names"), (local.as_str(), "pulling")] {
        let stolen = code_preview::Job { image: theirs.to_string(), ..job(&format!("roll-check-stolen-{id}"), "cat out.txt", vec![]) };
        let err = docker.prepare(&stolen, tree.path()).await.unwrap_err().to_string();
        assert!(err.contains(why), "{theirs}: {err}");
    }
    docker::docker(&["image", "rm", &local]).await.unwrap();
    let env = docker::docker(&["image", "inspect", "--format", "{{json .Config.Env}} {{index .Config.Labels \"sh.roll.code\"}} {{index .Config.Labels \"sh.roll.code.revision\"}}", &image]).await.unwrap();
    assert!(!env.contains("s3cr3t") && env.contains("\"SECRET_TOKEN=\"") && !env.contains("/roll-extra") && env.ends_with(" preview-image r1"), "{env}");
    docker.create(&job(&run, "cat out.txt; echo \"[$SECRET_TOKEN]\"", vec![]), &of).await.unwrap();
    let out = Arc::new(parking_lot::Mutex::new(docker::Tail::new(4096)));
    let code = docker.attach(&run, out.clone()).await.unwrap();
    docker.remove(&run).await;
    docker.remove_network(&preview).await;
    assert!(docker.remove_build(&image).await, "nothing uses it any more");
    assert_eq!((code, out.lock().text()), (0, "source\nsaw\n[]".to_string()));
}

/// A job as a preview's service is made: on its preview's network, with its port.
fn service_job(name: &str, preview: &str, network: Option<code_preview::isolation::Network>, run: &str) -> code_preview::Job {
    code_preview::Job {
        kind: code_preview::Kind::Preview,
        name: name.to_string(),
        image: IMAGE.to_string(),
        run: run.to_string(),
        env: Vec::new(),
        memory_mb: 64,
        cpus: 0.5,
        port: Some(8080),
        change: Some(preview.to_string()),
        deadline: Duration::from_secs(120),
        cache: None,
        network,
        hardened: false,
        disk_bytes: None,
        keep: false,
        own_image: false,
        watch: None,
    }
}

/// What `from` gets of `url` (busybox's wget, three seconds), or why it got nothing.
async fn fetched(from: &str, url: &str) -> anyhow::Result<String> {
    docker::docker(&["exec", from, "wget", "-q", "-T", "3", "-O", "-", url]).await
}

/// Two previews on one node: each on a network of its own, never Docker's default one, so a
/// service reaches its own preview's other service by name and nothing of the other preview's at
/// its bridge address (around roll's gate: its link, its sign-in). Made as a check's containers
/// are: no new privileges, capabilities dropped. And a preview's container with no network of
/// its own is refused rather than put on the default one.
#[tokio::test(flavor = "multi_thread")]
async fn a_previews_containers_reach_their_own_and_no_other_previews() {
    use code_preview::Isolation;
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let d = docker::Docker;
    let id = docker::random_suffix();
    let tree = tempfile::tempdir().unwrap();
    let (a, b) = (format!("roll-test-{id}-a"), format!("roll-test-{id}-b"));
    let (a_web, a_api, b_web) = (format!("{a}-web"), format!("{a}-api"), format!("{b}-web"));
    let serve = |who: &str| format!("mkdir -p /www && echo {who} > /www/index.html && exec httpd -f -p 8080 -h /www");
    let checked = async {
        let none = d.prepare(&service_job(&a_web, &a, None, "true"), tree.path()).await.unwrap_err().to_string();
        assert!(none.contains("never made on Docker's default network"), "{none}");
        assert!(docker::docker(&["inspect", "-f", "{{.Name}}", &a_web]).await.is_err(), "nothing was made of it");
        let (net_a, net_b) = (d.network(&a, false).await.unwrap().unwrap(), d.network(&b, false).await.unwrap().unwrap());
        let mut at = std::collections::HashMap::new();
        for (name, preview, net) in [(&a_web, &a, &net_a), (&a_api, &a, &net_a), (&b_web, &b, &net_b)] {
            d.prepare(&service_job(name, preview, Some(net.clone()), &serve(name)), tree.path()).await.unwrap();
            at.insert(name.clone(), d.start(name, 8080).await.unwrap());
        }
        // Each answers where it runs (so a refusal below is the network's, not a server not up).
        for name in [&a_web, &a_api, &b_web] {
            let mut said = String::new();
            for _ in 0..40 {
                said = fetched(name, "http://127.0.0.1:8080/").await.unwrap_or_default();
                if said == **name {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            assert_eq!(said, **name, "{}", docker::logs_tail(name, 20).await);
        }
        // Its own preview's other service: by name, and at its address on their network.
        assert_eq!(fetched(&a_web, &format!("http://{a_api}:8080/")).await.unwrap(), a_api);
        assert_eq!(fetched(&a_web, &format!("http://{}/", at[&a_api])).await.unwrap(), a_api);
        // The other preview's: not at its bridge address, either way, nor by its name.
        for (from, to) in [(&a_web, &b_web), (&a_api, &b_web), (&b_web, &a_web), (&b_web, &a_api)] {
            let got = fetched(from, &format!("http://{}/", at[to])).await;
            assert!(got.is_err(), "{from} read {to} at {}: {got:?}", at[to]);
            assert!(fetched(from, &format!("http://{to}:8080/")).await.is_err(), "{from} resolved {to}");
        }
        // On its preview's network only, nothing published, and hardened.
        for (name, net) in [(&a_web, &net_a), (&b_web, &net_b)] {
            let said = docker::docker(&["inspect", "-f", "{{range $n, $c := .NetworkSettings.Networks}}{{$n}} {{end}}|{{len .HostConfig.PortBindings}}|{{json .HostConfig.CapDrop}}|{{json .HostConfig.SecurityOpt}}|{{json .HostConfig.CapAdd}}", name]).await.unwrap();
            let parts: Vec<&str> = said.split('|').collect();
            assert_eq!((parts[0].trim(), parts[1], parts[2]), (net.name.as_str(), "0", "[\"ALL\"]"), "{said}");
            assert!(parts[3].contains("no-new-privileges") && !parts[4].contains("NET_RAW") && parts[4].contains("NET_BIND_SERVICE"), "{said}");
        }
        assert!(at.values().all(|addr| addr.ip().to_string().starts_with("10.253.")), "{at:?}");
    };
    // Whatever the checks say, nothing of the test's stays.
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(checked)).await;
    for name in [&a_web, &a_api, &b_web] {
        d.remove(name).await;
    }
    for preview in [&a, &b] {
        d.remove_network(preview).await;
        assert!(docker::docker(&["network", "inspect", "-f", "{{.Name}}", &docker::network_name(preview, false)]).await.is_err(), "its network goes with the preview");
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// A service's container writing past its disk's bound: held to it by the storage driver's quota
/// where this node has one (the write fails in the container), else measured over it, which is
/// what the runtime stops it for. A container within its bound is neither.
#[tokio::test(flavor = "multi_thread")]
async fn a_services_own_disk_is_bounded() {
    use code_preview::Isolation;
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let d = docker::Docker;
    let id = docker::random_suffix();
    let tree = tempfile::tempdir().unwrap();
    let (preview, name) = (format!("roll-test-{id}-disk"), format!("roll-test-{id}-disk-web"));
    const BOUND: u64 = 32 << 20;
    let checked = async {
        let net = d.network(&preview, false).await.unwrap().unwrap();
        // Room for what it writes in its page cache: its memory limit isn't what's measured.
        let job = code_preview::Job { disk_bytes: Some(BOUND), memory_mb: 256, ..service_job(&name, &preview, Some(net), "dd if=/dev/zero of=/big bs=1M count=64 2>/dev/null; echo wrote=$?; exec sleep 60") };
        d.prepare(&job, tree.path()).await.unwrap();
        d.start(&name, 8080).await.unwrap();
        let mut said = String::new();
        for _ in 0..40 {
            said = docker::logs_tail(&name, 5).await;
            if said.contains("wrote=") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        match docker::disk_bound() {
            Some(docker::DiskBound::Quota) => {
                assert!(said.contains("wrote=1"), "a write past the quota fails: {said}");
                assert_eq!(d.over_disk(&name, BOUND).await, None, "the quota holds it: nothing to watch");
            }
            bound => {
                assert_eq!(bound, Some(docker::DiskBound::Watched), "known once a container was made");
                assert!(said.contains("wrote=0"), "{said}");
                let over = d.over_disk(&name, BOUND).await;
                assert!(over.is_some_and(|bytes| bytes >= 64 << 20), "64 MiB written under a 32 MiB bound: {over:?}");
                assert_eq!(d.over_disk(&name, 1 << 30).await, None, "within a larger bound");
            }
        }
    };
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(checked)).await;
    d.remove(&name).await;
    d.remove_network(&preview).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// A check printing as fast as it can: everything it printed is kept, and past the cap the log is
/// cut and says so, never short and unmarked; the summary ends with its last line either way.
#[tokio::test(flavor = "multi_thread")]
async fn a_fast_checks_output_is_kept_whole_or_cut_at_its_cap() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    // About 26 MB and 2.3 MB, each in about a second.
    let toml = format!(
        "[checks.flood]\nimage = \"{IMAGE}\"\nrun = \"seq 1 2000000 | sed 's/^/unit /'; echo done\"\n\
         [checks.fast]\nimage = \"{IMAGE}\"\nrun = \"seq 1 180000 | sed 's/^/unit /'; echo done\"\n"
    );
    let (repo, _) = landed(&code, "fast", json!({ "roll.toml": { "content": toml } })).await;
    let c = ci();
    let change = code.create_change(&repo, &Caller::Admin, &json!({ "title": "c", "message": "c", "files": { "x": { "content": "1" } } }), None).await.unwrap();
    let settings = code.settings(&repo).await;
    let cs = code.store.resolve(&repo.id, &change.head).unwrap().unwrap();
    let numbers = [change.number];
    let job = code_control::ci::Job { repo: &repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&change), base: None, only: None, probe: false, changes: &numbers, rerun: None, look: false };
    code.ci_check(&job, &c.runner, &|| true, &|_| {}).await.unwrap();
    let get = async |path: String| {
        let req = Request::builder().uri(path).body(Body::empty()).unwrap();
        let res = code_control::api::router(code.clone()).oneshot(req).await.unwrap();
        serde_json::from_slice::<Value>(&axum::body::to_bytes(res.into_body(), 64 << 20).await.unwrap()).unwrap()
    };
    let runs = get(format!("/v1/code/changes/{}/runs", change.id)).await["runs"].clone();
    let run = |name: &str| runs.as_array().unwrap().iter().find(|r| r["check"] == name).cloned().unwrap();
    let log = async |r: &Value| {
        let (mut text, mut offset) = (String::new(), 0);
        loop {
            let v = get(format!("/v1/code/repos/acme/fast/ci/runs/{}/log?offset={offset}&limit=1048576", r["number"])).await;
            text.push_str(v["text"].as_str().unwrap());
            offset = v["next"].as_u64().unwrap();
            if offset >= v["size"].as_u64().unwrap() {
                return text;
            }
        }
    };
    let (flood, fast) = (run("flood"), run("fast"));
    for r in [&flood, &fast] {
        assert_eq!((r["status"].as_str(), r["log"]["incomplete"].as_bool()), (Some("success"), Some(false)), "{r}");
        assert!(r["summary"].as_str().unwrap().ends_with("done"), "{}", r["summary"]);
    }
    let fast_log = log(&fast).await;
    let want: String = (1..=180_000).map(|i| format!("unit {i}\n")).chain(["done\n".to_string()]).collect();
    assert_eq!(fast["log"]["cut"], false, "{fast}");
    assert!(fast_log == want, "{} bytes of {}, ending {:?}", fast_log.len(), want.len(), &fast_log[fast_log.len().saturating_sub(80)..]);
    let flood_log = log(&flood).await;
    let cap = code_control::ci::RunsConfig::default().log_cap;
    assert_eq!(flood["log"]["cut"], true, "{flood}");
    let marker = code_control::ci::logs::cut_marker(cap);
    assert!(flood_log.ends_with(&marker), "ends {:?}", &flood_log[flood_log.len().saturating_sub(300)..]);
    assert_eq!(flood_log.len() as u64, cap + marker.len() as u64);
    assert!(flood_log.starts_with("unit 1\nunit 2\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_untrusted_tree_gets_no_blessed_state() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let tree = files();
    let (repo, cs0) = landed(&code, "untrusted", Value::Object(tree.clone())).await;
    let c = ci();
    run_at(&c, &code, &repo, cs0, Stage::Landing, true, "t").await;
    c.pool.settled().await;
    assert_eq!(c.pool.counts().promoted, 1);
    // A fork's head (or a batch holding one), even at the landing stage and passing: cold,
    // nothing of the blessed state in it, and nothing of it kept.
    for stage in [Stage::Change, Stage::Landing] {
        let k = run_at(&c, &code, &repo, cs0, stage, false, "t").await;
        assert_eq!(k.status, CheckStatus::Success, "{}", summary(&k));
        assert!(summary(&k).contains("cold: code from outside the repo"), "{}", summary(&k));
        assert_eq!(seen(&k), clean(&tree, &[]), "{}", summary(&k));
    }
    c.pool.settled().await;
    assert_eq!(c.pool.counts().promoted, 1);
    let k = run_at(&c, &code, &repo, cs0, Stage::Change, true, "t").await;
    assert_eq!(seen(&k), clean(&tree, &OUTPUTS), "{}", summary(&k));
}

/// docs/code/proofs.md: a passing run says which files it read, looked at, listed and looked for
/// in vain, through the watcher in its container. Its setup may use the network; its run may not,
/// and says so. An untrusted run says nothing, and an image without `sh` fails as it did.
#[tokio::test(flavor = "multi_thread")]
async fn a_passing_run_says_what_it_used() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let dial = "nc -w 1 1.1.1.1 53 </dev/null; true";
    let toml = format!(
        "[checks.uses]\nimage = \"{IMAGE}\"\nsetup = \"{dial}\"\nrun = \"cat src/a.txt; ls docs; test -e src/none.txt; test -f src/b.txt\"\n\
         [checks.dials]\nimage = \"{IMAGE}\"\nrun = \"{dial}\"\n\
         [checks.shellless]\nimage = \"hello-world:latest\"\nrun = \"true\"\n"
    );
    let files = json!({ "roll.toml": { "content": toml }, "src/a.txt": { "content": "a\n" }, "src/b.txt": { "content": "b\n" }, "src/c.txt": { "content": "c\n" }, "docs/x.md": { "content": "x\n" } });
    let (repo, cs) = landed(&code, "used", files).await;
    let c = ci();
    let go = async |name: &str, trusted: bool| {
        let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted };
        c.runner.run(&repo, None, &tree, &code_preview::runner::queued(name), &code_control::ci::RunLog::discard()).await.unwrap()
    };
    let ran = go("uses", true).await;
    assert_eq!(ran.check.status, CheckStatus::Success, "{}", summary(&ran.check));
    let used = ran.used.expect("a watched run");
    let has = |v: &[String], p: &str| v.iter().any(|x| x == p);
    assert!(has(&used.read, "src/a.txt") && has(&used.looked, "src/b.txt") && has(&used.listed, "docs") && has(&used.missing, "src/none.txt"), "{used:?}");
    assert!(![&used.read, &used.looked].iter().any(|v| has(v, "src/c.txt")), "it never touched src/c.txt: {used:?}");
    assert_eq!((used.network.len(), used.lost.len()), (0, 0), "only its setup dialed: {used:?}");

    let used = go("dials", true).await.used.expect("a watched run");
    assert!(has(&used.network, "1.1.1.1:53"), "{used:?}");
    assert!(go("uses", false).await.used.is_none(), "code from outside isn't watched");
    let k = go("shellless", true).await.check;
    assert!(k.status == CheckStatus::Failure && summary(&k).contains("sh"), "{}", summary(&k));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_runs_at_once_share_a_generation_and_not_their_writes() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let script = "echo mine > mine-$(cat /proc/sys/kernel/random/uuid); echo c > /roll-cache/$(cat /proc/sys/kernel/random/uuid); sleep 2; echo files=$(ls mine-* | wc -l) cache=$(ls /roll-cache | wc -l)";
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    let (repo, cs) = landed(&code, "together", json!({ "roll.toml": { "content": toml }, "ci.sh": { "content": script } })).await;
    let c = ci();
    let (a, b) = tokio::join!(run_at(&c, &code, &repo, cs, Stage::Change, true, "t"), run_at(&c, &code, &repo, cs, Stage::Change, true, "t"));
    for k in [&a, &b] {
        assert!(summary(k).contains(", warm, ") && summary(k).ends_with("files=1 cache=1"), "{}", summary(k));
    }
    assert_eq!(c.pool.counts().based, 1, "one blessed state for both");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gitignore_change_rebuilds_the_blessed_state() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let mut tree = files();
    let (repo, cs0) = landed(&code, "ignores", Value::Object(tree.clone())).await;
    let c = ci();
    run_at(&c, &code, &repo, cs0, Stage::Landing, true, "t").await;
    c.pool.settled().await;
    // A change that edits a .gitignore runs cold: what's an output differs.
    let change = code.create_change(&repo, &Caller::Admin, &json!({ "title": "i", "message": "i", "files": { ".gitignore": { "content": "build/\n" } } }), None).await.unwrap();
    let k = run_at(&c, &code, &repo, code.store.resolve_or_404(&repo.id, &change.head).unwrap(), Stage::Change, true, "t").await;
    assert!(summary(&k).contains("cold: it changes a .gitignore"), "{}", summary(&k));
    // Once one lands, the state starts again from the head's tree.
    let cs1 = land(&code, &repo, &cs0, json!({ ".gitignore": { "content": "out/\nbuild/\n" } })).await;
    tree.insert(".gitignore".into(), json!({ "content": "out/\nbuild/\n" }));
    let k = run_at(&c, &code, &repo, cs1, Stage::Change, true, "t").await;
    assert!(summary(&k).contains(", warm, "), "{}", summary(&k));
    assert_eq!(seen(&k), clean(&tree, &[]), "{}", summary(&k));
    assert_eq!(c.pool.counts().based, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn flattening_keeps_what_the_generation_shows() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let (repo, mut cs) = landed(&code, "flat", Value::Object(files())).await;
    let c = ci();
    // Promotions over landings that edit, delete and add: layers with whiteouts and directories
    // made again.
    for (i, change) in [json!({ "README.md": { "content": "# 1\n" } }), json!({ "docs/a.md": { "delete": true } }), json!({ "src/n/z.rs": { "content": "z\n" } })].into_iter().enumerate() {
        run_at(&c, &code, &repo, cs, Stage::Landing, true, "t").await;
        c.pool.settled().await;
        assert_eq!(c.pool.counts().promoted, i as u64 + 1);
        cs = land(&code, &repo, &cs, change).await;
    }
    let key = code_preview::pool::Key { repo: repo.id.clone(), check: "t".into(), image: IMAGE.into(), secrets: None };
    assert_eq!(c.pool.generation(&key).unwrap().layers().len(), 7);
    let before = run_at(&c, &code, &repo, cs, Stage::Change, true, "t").await;
    c.pool.flatten(&key).await.unwrap();
    assert_eq!(c.pool.generation(&key).unwrap().layers().len(), 1);
    let after = run_at(&c, &code, &repo, cs, Stage::Change, true, "t").await;
    assert_eq!(seen(&after), seen(&before), "{}\n---\n{}", summary(&before), summary(&after));
    assert!(seen(&after).contains(&"./src/n/z.rs=z".to_string()) && !seen(&after).iter().any(|l| l.starts_with("./docs/a.md")), "{}", summary(&after));
    c.pool.settled().await;
    assert_eq!(c.pool.counts().flattened, 1);
    assert!(c.pool.counts().collected >= 7, "{:?}", c.pool.counts());
}

#[tokio::test(flavor = "multi_thread")]
async fn renamed_directories_promote_exactly_the_heads_tracked_files() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let look = LOOK_AND_WRITE.lines().take(3).collect::<Vec<_>>().join("\n");
    let mut tree = files();
    tree.insert("look.sh".into(), json!({ "content": look }));
    tree.insert("lib/l.rs".into(), json!({ "content": "l\n" }));
    let toml = format!("[checks.mv]\nimage = \"{IMAGE}\"\nrun = \"sh look.sh; mv src moved\"\n[checks.swap]\nimage = \"{IMAGE}\"\nrun = \"sh look.sh; rm -rf lib && mv src lib\"\n");
    tree.insert("roll.toml".into(), json!({ "content": toml }));
    let (repo, cs) = landed(&code, "renames", Value::Object(tree.clone())).await;
    let c = ci();
    // A directory moved away, and one moved over a tracked one: either way the next run sees the
    // head's tracked files and nothing untracked the rules don't cover.
    for check in ["mv", "swap"] {
        let k = run_at(&c, &code, &repo, cs, Stage::Landing, true, check).await;
        assert_eq!(k.status, CheckStatus::Success, "{}", summary(&k));
        c.pool.settled().await;
        let k = run_at(&c, &code, &repo, cs, Stage::Change, true, check).await;
        assert_eq!(seen(&k), clean(&tree, &[]), "{check}: {}", summary(&k));
    }
    assert_eq!(c.pool.counts().promoted, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landed_revert_starts_the_blessed_state_again() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let mut tree = files();
    let (repo, cs0) = landed(&code, "reverted", Value::Object(tree.clone())).await;
    let c = ci();
    run_at(&c, &code, &repo, cs0, Stage::Landing, true, "t").await;
    c.pool.settled().await;
    assert_eq!(c.pool.counts().promoted, 1);
    // A revert lands, in roll's own words (`Code::revert`): whatever the state carries may be the
    // reverted change's (a cache entry, an output), so the next run starts from the head's tree.
    let msg = format!("Revert \"more\"\n\nThis reverts {} (git 0000).\n", code_control::cs_id(&cs0));
    let w = json!({ "message": msg, "base": code_control::cs_id(&cs0), "files": { "docs/b.md": { "content": "b\n" } } });
    let l = code.land_api(&repo, &Caller::Admin, &serde_json::from_value(w).unwrap(), None, false).await.unwrap();
    let cs1 = code.store.resolve_or_404(&repo.id, l["changeset"].as_str().unwrap()).unwrap();
    tree.insert("docs/b.md".into(), json!({ "content": "b\n" }));
    let k = run_at(&c, &code, &repo, cs1, Stage::Change, true, "t").await;
    assert_eq!(seen(&k), clean(&tree, &[]), "{}", summary(&k));
    assert_eq!(c.pool.counts().reverted, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sparse_file_past_the_bound_isnt_promoted() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"ls out 2>/dev/null; mkdir -p out && truncate -s 20G out/big && du -k out/big\"\n");
    let (repo, cs) = landed(&code, "sparse", json!({ "roll.toml": { "content": toml }, ".gitignore": { "content": "out/\n" } })).await;
    let c = ci();
    // 20 GiB apparent, a few KiB on disk: copying it (a flatten) would write it whole.
    let k = run_at(&c, &code, &repo, cs, Stage::Landing, true, "t").await;
    assert_eq!(k.status, CheckStatus::Success, "{}", summary(&k));
    assert!(summary(&k).contains("not kept for the next runs: what it wrote (20480 MiB) is past ROLL_CODE_RUNNER_PROMOTE_MAX_MB"), "{}", summary(&k));
    c.pool.settled().await;
    assert_eq!((c.pool.counts().promoted, c.pool.counts().too_big), (0, 1));
    let k = run_at(&c, &code, &repo, cs, Stage::Change, true, "t").await;
    assert!(!summary(&k).contains("\nbig"), "{}", summary(&k));
    c.pool.settled().await;
    assert_eq!(runs_left(&c).await, "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cache_of_too_many_entries_isnt_promoted() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"ls /roll-cache | wc -l; for i in $(seq 1 300); do : > /roll-cache/e$i; done\"\n");
    let (repo, cs) = landed(&code, "entries", json!({ "roll.toml": { "content": toml } })).await;
    // Empty files: no bytes to speak of, but every one an inode.
    let c = ci_with(|c| c.promote_max_entries = 200);
    let k = run_at(&c, &code, &repo, cs, Stage::Landing, true, "t").await;
    assert!(summary(&k).contains("not kept for the next runs: what it wrote (") && summary(&k).contains("entries) is past ROLL_CODE_RUNNER_PROMOTE_MAX_ENTRIES (200)"), "{}", summary(&k));
    c.pool.settled().await;
    assert_eq!((c.pool.counts().promoted, c.pool.counts().too_big), (0, 1));
    let k = run_at(&c, &code, &repo, cs, Stage::Change, true, "t").await;
    assert!(summary(&k).ends_with("\n\n0"), "{}", summary(&k));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn package_managers_work_in_hardened_containers() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = "[checks.apt]\nimage = \"debian:stable-slim\"\nrun = \"apt-get update -qq && apt-get install -y -qq file >/dev/null && file --version | head -1\"\n\
                [checks.apk]\nimage = \"alpine:3\"\nrun = \"apk add -q file && file --version | head -1\"\n\
                [checks.apt-cold]\nimage = \"debian:stable-slim\"\nrun = \"apt-get update -qq && apt-get install -y -qq file >/dev/null && file --version | head -1\"\nfresh = true\n";
    let (repo, cs) = landed(&code, "packages", json!({ "roll.toml": { "content": toml } })).await;
    let c = ci();
    for name in ["apt", "apk", "apt-cold"] {
        let k = run_at(&c, &code, &repo, cs, Stage::Change, true, name).await;
        println!("{name}: {}", summary(&k).replace('\n', " | "));
        assert_eq!(k.status, CheckStatus::Success, "{name}: {}", summary(&k));
    }
}

/// docs/code/ci.md, "Measured": cold (`fresh = true`: a container of its own with the tree
/// copied in) against warm (a container of its own over the blessed state), the arms
/// interleaved. `MEASURE_ROUNDS` (default 10).
/// `cargo test -p code-preview --test docker measure_cold_and_warm -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn measure_cold_and_warm() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let rounds: usize = std::env::var("MEASURE_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(10);
    let (code, _dir) = bare();
    let toml = format!("[checks.cold]\nimage = \"{IMAGE}\"\nrun = \"echo hi\"\nfresh = true\n[checks.warm]\nimage = \"{IMAGE}\"\nrun = \"echo hi\"\n");
    let mut files = serde_json::Map::new();
    files.insert("roll.toml".into(), json!({ "content": toml }));
    for i in 0..200 {
        files.insert(format!("src/m{}/f{i}.txt", i % 10), json!({ "content": format!("file {i}\n").repeat(20) }));
    }
    let (repo, cs0) = landed(&code, "measure", Value::Object(files)).await;
    let c = ci();
    let syncs = std::sync::Mutex::new((Vec::new(), Vec::new()));
    let one = async |cs: ChangesetId, name: &str, stage: Stage| {
        let ran = c.runner.run(&repo, None, &Tree { code: &code, repo: &repo.id, cs, stage, trusted: true }, &code_preview::runner::queued(name), &code_control::ci::RunLog::discard()).await.unwrap();
        assert_eq!(ran.check.status, CheckStatus::Success, "{:?}", ran.check.summary);
        let t = ran.timings.unwrap();
        let mut s = syncs.lock().unwrap();
        if name == "warm" { s.1.push(t.sync) } else { s.0.push(t.sync) }
        t.first_output.unwrap()
    };
    // The blessed state is made once, not measured.
    one(cs0, "warm", Stage::Change).await;
    let mut n = 0;
    let mut change = async || {
        n += 1;
        let c = code.create_change(&repo, &Caller::Admin, &json!({ "title": "m", "message": "m", "base": code_control::cs_id(&cs0), "files": { format!("src/m{}/f{n}.txt", n % 10): { "content": format!("changed {n}\n") } } }), None).await.unwrap();
        code.store.resolve_or_404(&repo.id, &c.head).unwrap()
    };
    let (mut cold, mut warm) = (Vec::new(), Vec::new());
    for r in 0..rounds {
        let cs = change().await;
        if r % 2 == 0 {
            cold.push(one(cs, "cold", Stage::Change).await);
            warm.push(one(cs, "warm", Stage::Change).await);
        } else {
            warm.push(one(cs, "warm", Stage::Change).await);
            cold.push(one(cs, "cold", Stage::Change).await);
        }
    }
    // 20 checks on successive changes against one main, blocks interleaved.
    let (mut cold20, mut warm20) = (Vec::new(), Vec::new());
    for block in 0..4 {
        let arm = if [0, 3].contains(&block) { "cold" } else { "warm" };
        let mut css = Vec::new();
        for _ in 0..20 {
            css.push(change().await);
        }
        let t = Instant::now();
        for cs in css {
            one(cs, arm, Stage::Change).await;
        }
        if arm == "cold" { cold20.push(t.elapsed()) } else { warm20.push(t.elapsed()) }
    }
    // 20 successive landings, each checked at the landing stage (warm ones promoted).
    let (mut coldl, mut warml) = (Vec::new(), Vec::new());
    let mut head = cs0;
    for block in 0..4 {
        let arm = if [0, 3].contains(&block) { "cold" } else { "warm" };
        let t = Instant::now();
        for _ in 0..20 {
            n += 1;
            head = land(&code, &repo, &head, json!({ format!("src/m{}/f{n}.txt", n % 10): { "content": format!("landed {n}\n") } })).await;
            one(head, arm, Stage::Landing).await;
        }
        if arm == "cold" { coldl.push(t.elapsed()) } else { warml.push(t.elapsed()) }
    }
    c.pool.settled().await;
    let show = |what: &str, v: &mut Vec<Duration>| {
        v.sort();
        println!("{what}: median {:.0} ms, min {:.0} ms, max {:.0} ms, n {}", v[v.len() / 2].as_secs_f64() * 1e3, v[0].as_secs_f64() * 1e3, v[v.len() - 1].as_secs_f64() * 1e3, v.len());
    };
    println!("load {}", std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim());
    show("first output, cold", &mut cold);
    show("first output, warm", &mut warm);
    show("20 checks on changes, cold", &mut cold20);
    show("20 checks on changes, warm", &mut warm20);
    show("20 landings checked, cold", &mut coldl);
    show("20 landings checked, warm (promoting)", &mut warml);
    let mut s = syncs.lock().unwrap();
    show("sync, cold (container made, tree copied in)", &mut s.0);
    show("sync, warm (layer written, volumes and container made)", &mut s.1);
    println!("{:?}", c.pool.counts());
}

/// A realistic build: `npm install` of a few packages and a script that needs them, cold
/// against warm on successive landings (warm ones promoted, so `node_modules` and npm's cache
/// carry over). `cargo test -p code-preview --test docker measure_a_node_build -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn measure_a_node_build() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let image = "node:22-bookworm-slim";
    let run = "npm install --no-audit --no-fund --loglevel=error && node index.js";
    let toml = format!("[checks.cold]\nimage = \"{image}\"\nrun = \"{run}\"\nfresh = true\nmemory = 2048\ntimeout = 600\n[checks.warm]\nimage = \"{image}\"\nrun = \"{run}\"\nmemory = 2048\ntimeout = 600\n");
    let pkg = r#"{ "name": "m", "version": "1.0.0", "private": true, "dependencies": { "express": "4.21.2", "lodash": "4.17.21", "typescript": "5.7.3" } }"#;
    let (repo, mut head) = landed(&code, "node", json!({ "roll.toml": { "content": toml }, "package.json": { "content": pkg }, ".gitignore": { "content": "node_modules/\n" }, "index.js": { "content": "require('express'); require('lodash'); console.log('built 0')\n" } })).await;
    let c = ci();
    let (mut cold, mut warm) = (Vec::new(), Vec::new());
    for i in 1..=8 {
        head = land(&code, &repo, &head, json!({ "index.js": { "content": format!("require('express'); require('lodash'); console.log('built {i}')\n") } })).await;
        let order = if i % 2 == 0 { ["cold", "warm"] } else { ["warm", "cold"] };
        for arm in order {
            let t = Instant::now();
            let ran = c.runner.run(&repo, None, &Tree { code: &code, repo: &repo.id, cs: head, stage: Stage::Landing, trusted: true }, &code_preview::runner::queued(arm), &code_control::ci::RunLog::discard()).await.unwrap();
            assert_eq!(ran.check.status, CheckStatus::Success, "{:?}", ran.check.summary);
            println!("{i} {arm}: {:.1} s ({})", t.elapsed().as_secs_f64(), summary(&ran.check).lines().next().unwrap_or_default());
            if arm == "cold" { cold.push(t.elapsed()) } else { warm.push(t.elapsed()) }
            c.pool.settled().await;
        }
    }
    // The first warm run builds from nothing, as cold ones do.
    for (what, v) in [("cold", &mut cold), ("warm, after the first", &mut warm.split_off(1))] {
        v.sort();
        println!("{what}: median {:.1} s, min {:.1} s, max {:.1} s, n {}", v[v.len() / 2].as_secs_f64(), v[0].as_secs_f64(), v[v.len() - 1].as_secs_f64(), v.len());
    }
    println!("{:?}", c.pool.counts());
}

/// roll secrets with one environment, `staging`, which `usr_ada` lets runners receive.
struct StagingSecrets;

#[async_trait::async_trait]
impl code_control::SecretEnv for StagingSecrets {
    async fn for_repo(&self, _: &str, environment: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::ensure!(environment == "staging", "no such environment");
        Ok(vec![("DEPLOY_TOKEN".into(), "s3cret-staging-value".into())])
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
    async fn enable_for_runner(&self, _: &str, _: &str, _: &code_control::SecretsAsker) -> code_control::Result<String> {
        Ok("usr_ada".into())
    }
    async fn enabler_reveals(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

/// roll CI on an owner's own machine (docs/code/ci-runners.md), for real: the runner (`ci_runner`,
/// in process, on this machine's Docker) takes a change's checks over its link and runs each in a
/// hardened container: one passes, one fails with its code, one prints a secret value (masked in
/// roll's log, which never saw it in the clear: it went sealed), one runs past its timeout. Every
/// container the runner made is gone afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn a_runner_on_this_machines_docker_runs_a_changes_checks() {
    let _serial = SERIAL.lock().await;
    if std::env::var_os("ROLL_E2E").is_none() || !docker_or_skip().await {
        eprintln!("skipping: set ROLL_E2E=1 (with Docker) to run a runner on this machine's Docker");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let router = code_control::api::router(code.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    code.set_secret_env(Arc::new(StagingSecrets));
    code.create_owner(&Caller::Admin, "acme", OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    let toml = format!(
        "[checks.ok]\nimage = \"{IMAGE}\"\nrun = \"test -f README.md && echo fine\"\n\
         [checks.bad]\nimage = \"{IMAGE}\"\nrun = \"echo boom >&2; exit 3\"\n\
         [checks.secret]\nimage = \"{IMAGE}\"\nrun = \"echo token=$DEPLOY_TOKEN\"\nsecrets = \"staging\"\n\
         [checks.slow]\nimage = \"{IMAGE}\"\nrun = \"sleep 30\"\ntimeout = 2\n"
    );
    let files = json!({ "README.md": { "content": "# hi\n" }, "roll.toml": { "content": toml } });
    code.land_api(&repo, &Caller::Admin, &serde_json::from_value(json!({ "message": "m", "files": files })).unwrap(), None, false).await.unwrap();
    let http = reqwest::Client::new();
    let reg: Value = http.post(format!("{api}/v1/code/owners/acme/ci/runners")).json(&json!({ "name": "box" })).send().await.unwrap().json().await.unwrap();
    let (token, runner_id) = (reg["token"].as_str().unwrap().to_string(), reg["runner"]["id"].as_str().unwrap().to_string());
    assert!(http.put(format!("{api}/v1/code/repos/acme/web/ci/runners/box")).json(&json!({ "environments": ["staging"] })).send().await.unwrap().status().is_success());
    let state = tempfile::tempdir().unwrap();
    let cfg = ci_runner::Config { api: api.clone(), token, slots: 4, state: state.path().to_path_buf(), version: "test".into(), engine: ci_runner::Engine::Docker, watch: true, machine: None };
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let up = tokio::spawn(ci_runner::up(cfg, |e| eprintln!("runner: {e:?}"), async move {
        let _ = stop_rx.await;
    }));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !code_control::ci_runners::store::runners(code.db.sql(), &repo.owner_id).unwrap().iter().any(|r| r.seen_until > code_sql::now_ms()) {
        assert!(Instant::now() < deadline, "the runner never came online");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let c = code.create_change(&repo, &Caller::Admin, &json!({ "title": "c", "message": "c", "files": { "x.txt": { "content": "x" } } }), None).await.unwrap();
    let cs = code.store.resolve_or_404(&repo.id, &c.head).unwrap();
    let settings = code.settings(&repo).await;
    let job = code_control::ci::Job { repo: &repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: &[1], rerun: None, look: false };
    let runner = CheckRunner::new(Arc::new(docker::Docker), 4).with_secrets(Arc::new(StagingSecrets));
    let checks = tokio::time::timeout(Duration::from_secs(300), code.ci_check(&job, &runner, &|| true, &|_| {})).await.expect("the checks end").unwrap();
    let get = |name: &str| checks.iter().find(|k| k.name == name).unwrap().clone();
    let log = |k: &code_control::model::Check| {
        let (code, repo, n, http, api) = (code.clone(), repo.clone(), k.decision.as_ref().unwrap().run.unwrap() as i64, http.clone(), api.clone());
        async move {
            let row = code.db.ci_run(&repo.id, n).unwrap().unwrap();
            assert_eq!(row.runner.as_ref().map(|r| r.1.as_str()), Some("box"), "{row:?}");
            let piece: Value = http.get(format!("{api}/v1/code/repos/acme/web/ci/runs/{n}/log")).send().await.unwrap().json().await.unwrap();
            piece["text"].as_str().unwrap_or_default().to_string()
        }
    };
    let ok = get("ok");
    assert_eq!(ok.status, CheckStatus::Success, "{:?}", ok.summary);
    assert!(log(&ok).await.contains("fine"));
    // roll's watcher ran beside it there, and the runner sent what the pass used.
    if ci_watch::watcher().is_some() {
        let files: Value = http.get(format!("{api}/v1/code/repos/acme/web/ci/runs/{}/files", ok.decision.as_ref().unwrap().run.unwrap())).send().await.unwrap().json().await.unwrap();
        assert!(files.to_string().contains("README.md"), "{files}");
    }
    let bad = get("bad");
    assert!(bad.status == CheckStatus::Failure && bad.summary.as_deref().unwrap().contains("exit code 3"), "{:?}", bad.summary);
    let secret = get("secret");
    assert_eq!(secret.status, CheckStatus::Success, "{:?}", secret.summary);
    let text = log(&secret).await;
    assert!(text.contains("token=***") && !text.contains("s3cret"), "{text}");
    let slow = get("slow");
    assert!(slow.status == CheckStatus::Failure && slow.summary.as_deref().unwrap().contains("timed out"), "{:?}", slow.summary);
    let _ = stop_tx.send(());
    let _ = up.await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let left = docker::docker(&["ps", "-aq", "--filter", &format!("label=sh.roll.ci-runner={runner_id}")]).await.unwrap();
        if left.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "the runner left containers: {left}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
