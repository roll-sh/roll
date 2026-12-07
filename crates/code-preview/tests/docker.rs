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
use code_preview::images::{Images, Registries};
use code_preview::pool::docker::{DockerBackend, Drain, HELPER_IMAGE};
use code_preview::pool::{Host, HostAccess};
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
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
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
    // roll refuses the name itself (no registry asked): the table's, never an exit code.
    assert_eq!(noimage.outcome, RunOutcome::CouldntRun { cause: Cause::Spec, about: Some(About::Image) }, "{:?}", noimage.check.summary);
    assert!(noimage.check.summary.unwrap().starts_with("this check can't run: \"Not-A-Reference:1\" isn't an image reference"));
    // Nothing is left behind.
    assert_eq!(check_containers_after(30).await, "");

    let s = store(json!({ "roll.toml": { "content": "[checks.x]\nimage = \"a\"\n" } })).await;
    let plan = runner.plan(&s.repo, &s.tree()).await.unwrap();
    assert_eq!((plan.len(), plan[0].name.as_str(), plan[0].status), (1, "roll.toml", CheckStatus::Failure));
}

// ── helpers ──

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
    ci_on(tune, Images::current())
}

/// [`ci_with`], check images resolved by `images`.
fn ci_on(tune: impl FnOnce(&mut PoolConfig), images: Arc<Images>) -> Ci {
    let prefix = format!("roll-ci-test-{}", docker::random_suffix());
    let mut config = PoolConfig { node: Size { millicpus: 4000, memory_mb: 8192 }, disk_mb: 20 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000, host_access: code_preview::pool::HostAccess::Allow };
    tune(&mut config);
    let pool = Pool::new(DockerBackend::with_images(Engine::local().expect("a local Docker socket"), &prefix, Drain::default(), images), config);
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
    let job = code_control::ci::Job { repo: &repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&change), base: None, only: None, probe: false, changes: &numbers, rerun: None };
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

/// roll secrets with one environment, `staging`.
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
    let cfg = ci_runner::Config { api: api.clone(), token, slots: 4, state: state.path().to_path_buf(), version: "test".into(), engine: ci_runner::Engine::Docker };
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
    let job = code_control::ci::Job { repo: &repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: &[1], rerun: None };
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

// ── what a check can reach of the node (docs/code/ci.md, "Images" and "The host") ──

/// One check `t` of `image` running `run`, on a repo of its own, as a change's.
async fn one_check(c: &Ci, name: &str, image: &str, run: &str) -> code_control::Ran {
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{image}\"\nrun = \"{run}\"\ntimeout = 60\n");
    let (repo, cs) = landed(&code, name, json!({ "roll.toml": { "content": toml } })).await;
    c.runner.run(&repo, None, &Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true }, &code_preview::runner::queued("t"), &code_control::ci::RunLog::discard()).await.unwrap()
}

/// An image that's on the node only (another owner's private image, a build of roll's): a check
/// naming it never runs, and the node's copy of a public image runs by its registry's digest.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_cant_run_an_image_that_is_only_on_the_node() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    // Public content under a name no registry gives anyone: what a tenant's pull with its own
    // credentials, or a local build, leaves on the node.
    let local = format!("roll-ci-test-{}/private:v1", docker::random_suffix());
    docker::docker(&["pull", "-q", HELPER_IMAGE]).await.unwrap();
    docker::docker(&["image", "tag", HELPER_IMAGE, &local]).await.unwrap();
    let c = ci();
    let mine = one_check(&c, "theirs", &local, "echo ran").await;
    let public = one_check(&c, "public", IMAGE, "echo ran").await;
    let _ = docker::docker(&["image", "rm", &local]).await;
    assert_eq!(mine.outcome, RunOutcome::CouldntRun { cause: Cause::Spec, about: Some(About::Image) }, "{:?}", mine.check.summary);
    let s = mine.check.summary.unwrap();
    assert!(s.contains("without credentials, or it doesn't exist") && !s.contains("ran\n"), "{s}");
    assert_eq!(public.check.status, CheckStatus::Success, "{:?}", public.check.summary);
}

/// A registry host the node doesn't pull from is never dialled (by roll or the daemon); a listed
/// one that redirects isn't followed, and the daemon is never asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_checks_image_never_makes_the_node_dial_a_host_it_doesnt_pull_from() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    // Whatever connects or asks, recorded.
    async fn recorder(answer: Option<String>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |req: Request<Body>| {
            let (log, answer) = (log.clone(), answer.clone());
            async move {
                log.lock().unwrap().push(format!("{} {}", req.method(), req.uri()));
                match answer {
                    Some(to) => axum::response::Response::builder().status(StatusCode::TEMPORARY_REDIRECT).header("location", to).body(Body::empty()).unwrap(),
                    None => axum::response::Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                }
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (addr, seen)
    }
    let (inside, inside_seen) = recorder(None).await;
    // The node's own lists (the defaults): a private address isn't one.
    let c = ci();
    let r = one_check(&c, "private", &format!("{inside}/acme/app:v1"), "true").await;
    assert_eq!(r.outcome, RunOutcome::CouldntRun { cause: Cause::Spec, about: Some(About::Image) }, "{:?}", r.check.summary);
    assert!(r.check.summary.as_deref().unwrap().contains("this node pulls check images only from docker.io"), "{:?}", r.check.summary);
    // A registry listed for development (a private one allowed) that redirects to another place.
    let (registry, registry_seen) = recorder(Some(format!("http://{inside}/internal"))).await;
    let images = Arc::new(Images::new(Registries::Listed(vec![registry.clone()]), true).unwrap());
    let c = ci_on(|_| {}, images);
    let r = one_check(&c, "redirects", &format!("{registry}/acme/app:v1"), "true").await;
    assert_eq!(r.outcome, RunOutcome::CouldntRun { cause: Cause::Spec, about: Some(About::Image) }, "{:?}", r.check.summary);
    assert!(r.check.summary.as_deref().unwrap().contains("a redirect, which roll doesn't follow"), "{:?}", r.check.summary);
    tokio::time::sleep(Duration::from_millis(500)).await;
    // roll asked the listed registry once for the manifest; nothing went where it redirected,
    // and the daemon (whose pull starts with `GET /v2/`) asked nothing.
    assert_eq!(*registry_seen.lock().unwrap(), ["HEAD /v2/acme/app/manifests/v1"]);
    assert!(inside_seen.lock().unwrap().is_empty(), "{:?}", inside_seen.lock().unwrap());
}

/// A check's container has no name for the node's host, and a node whose host answers on the
/// checks' network refuses checks (`HostAccess::Refuse`) until the deployer's rule closes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_doesnt_reach_the_nodes_host() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let c = ci();
    let r = one_check(&c, "hostless", IMAGE, "! grep -q host.docker.internal /etc/hosts && echo no host name").await;
    assert_eq!(r.check.status, CheckStatus::Success, "{:?}", r.check.summary);
    // What the probe says, against what a container on the checks' network reaches of the
    // host's SSH port (a port most hosts listen on everywhere).
    let host = c.pool.backend().host_open().await.unwrap();
    let net = docker::Hardening::current().network.clone();
    let gw = docker::docker(&["network", "inspect", "-f", "{{(index .IPAM.Config 0).Gateway}}", &net]).await.unwrap();
    let ssh = docker::docker(&["run", "--rm", "--label", &format!("sh.roll.code.ci={}", c.prefix), "--network", &net, HELPER_IMAGE, "nc", "-z", "-w", "2", &gw, "22"]).await.is_ok();
    let listens = std::fs::read_to_string("/proc/net/tcp").unwrap_or_default().lines().any(|l| l.split_whitespace().nth(1) == Some("00000000:0016") && l.split_whitespace().nth(3) == Some("0A"));
    if ssh && listens {
        assert!(matches!(&host, Host::Open(what) if what.contains("22") || what.contains("any port")), "{host:?}");
    }
    let refusing = ci_with(|c| c.host_access = HostAccess::Refuse);
    let r = one_check(&refusing, "refused", IMAGE, "echo ran").await;
    match &host {
        Host::Open(_) => {
            assert_eq!(r.outcome, RunOutcome::CouldntRun { cause: Cause::Roll, about: None }, "{:?}", r.check.summary);
            assert!(r.check.summary.as_deref().unwrap().contains("this node's checks can reach its host"), "{:?}", r.check.summary);
        }
        _ => {
            eprintln!("this host answers nothing on {net} ({host:?}): the refusal isn't exercised here");
            assert_eq!(r.check.status, CheckStatus::Success, "{:?}", r.check.summary);
        }
    }
}

/// docs/code/ci.md, "Measured": what resolving a check's image costs on a node: its first check
/// of it (the registry asked, anonymously, for the digest) and every later one (the answer kept).
/// `cargo test -p code-preview --test docker measure_image_resolution -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn measure_image_resolution() {
    for image in [IMAGE, "node:22-bookworm-slim", "rust:1", "ghcr.io/astral-sh/uv:latest"] {
        let mut first = Vec::new();
        for _ in 0..5 {
            let images = Arc::new(Images::new(Registries::Listed(code_preview::images::DEFAULT_REGISTRIES.map(String::from).to_vec()), false).unwrap());
            let t = Instant::now();
            images.pin(image).await.unwrap();
            first.push(t.elapsed());
        }
        let images = Images::current();
        images.pin(image).await.unwrap();
        let t = Instant::now();
        for _ in 0..1000 {
            images.pin(image).await.unwrap();
        }
        first.sort();
        println!("{image}: first {:.0} ms median ({:.0}-{:.0}), then {:.1} µs each", first[2].as_secs_f64() * 1e3, first[0].as_secs_f64() * 1e3, first[4].as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e6 / 1000.0);
    }
}
