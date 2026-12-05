//! Checks and previews against real Docker: checks on a change, a preview reached through the
//! host router, post-merge checks opening and closing a `broken-main` work item, and the preview
//! going away when its change lands. Skipped when `docker info` fails, unless
//! `ROLL_CODE_DOCKER_REQUIRED` is set.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use code_control::model::{CheckStatus, OwnerKind, RepoRow};
use code_control::{Caller, Code, Config, Runner, Stage, Tree};
use code_preview::pool::Size;
use code_preview::pool::docker::DockerRunners;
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
    let (code, _dir) = bare();
    let (repo, cs) = landed(
        &code,
        "runs",
        json!({
            "README.md": { "content": "# hi\n" },
            "roll.toml": { "content": format!(
                "[checks.ok]\nimage = \"{IMAGE}\"\nrun = \"test -f README.md && echo fine\"\n\
                 [checks.bad]\nimage = \"{IMAGE}\"\nrun = \"echo boom >&2; exit 3\"\n\
                 [checks.slow]\nimage = \"{IMAGE}\"\nrun = \"sleep 30\"\ntimeout = 2\n"
            ) },
        }),
    )
    .await;
    let runner = CheckRunner::new(Arc::new(docker::Docker), 3);
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let plan = runner.plan(&repo, &tree).await.unwrap();
    assert_eq!(plan.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["bad", "ok", "slow"]);
    assert!(plan.iter().all(|k| k.status == CheckStatus::Queued));
    let (bad, ok, slow) = tokio::join!(runner.run(&repo, None, &tree, &plan[0]), runner.run(&repo, None, &tree, &plan[1]), runner.run(&repo, None, &tree, &plan[2]),);
    let (bad, ok, slow) = (bad.unwrap().check, ok.unwrap().check, slow.unwrap().check);
    assert_eq!(ok.status, CheckStatus::Success, "{:?}", ok.summary);
    assert!(ok.summary.as_deref().unwrap().contains("fine"));
    assert_eq!(bad.status, CheckStatus::Failure);
    let s = bad.summary.unwrap();
    assert!(s.contains("exit code 3") && s.contains("boom"), "{s}");
    assert_eq!(slow.status, CheckStatus::Failure);
    assert!(slow.summary.unwrap().contains("timed out"));
    // Nothing is left behind.
    assert_eq!(check_containers_after(30).await, "");

    let cs = land(&code, &repo, &cs, json!({ "roll.toml": { "content": "[checks.x]\nimage = \"a\"\n" } })).await;
    let plan = runner.plan(&repo, &Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true }).await.unwrap();
    assert_eq!((plan.len(), plan[0].name.as_str(), plan[0].status), (1, "roll.toml", CheckStatus::Failure));
}

// ── warm runners ──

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

/// Removes a repo's runners and cache when a test ends, passed or not.
struct Gone(String);

impl Drop for Gone {
    fn drop(&mut self) {
        use std::process::Command;
        let filter = format!("label=sh.roll.code.repo={}", self.0);
        if let Ok(o) = Command::new("docker").args(["ps", "-aq", "--filter", &filter]).output() {
            for id in String::from_utf8_lossy(&o.stdout).split_whitespace() {
                let _ = Command::new("docker").args(["rm", "-f", id]).output();
            }
        }
        for stage in ["change", "landing"] {
            let _ = Command::new("docker").args(["volume", "rm", "-f", &format!("roll-code-cache-{}-{stage}", self.0)]).output();
        }
    }
}

/// A pool of runners of 2 CPUs and 2 GiB (two default checks), on a node bound of 4 CPUs.
fn test_pool() -> Arc<Pool> {
    let config = PoolConfig {
        runner: Size { millicpus: 2000, memory_mb: 2048 },
        node: Size { millicpus: 4000, memory_mb: 8192 },
        slots: 4,
        runners: 8,
        idle: Duration::from_secs(600),
        keep: Duration::from_secs(3600),
        disk_mb: 20 << 10,
    };
    Pool::new(Arc::new(DockerRunners::new(code_preview::engine::Engine::local().expect("a local Docker socket"))), config)
}

async fn run(runner: &CheckRunner, repo: &RepoRow, tree: &Tree<'_>, name: &str) -> code_control::model::Check {
    runner.run(repo, None, tree, &code_preview::runner::queued(name)).await.unwrap().check
}

fn summary(k: &code_control::model::Check) -> &str {
    k.summary.as_deref().unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_checks_share_one_warm_runner() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let host = |n: &str| format!("[checks.{n}]\nimage = \"{IMAGE}\"\nrun = \"sleep 1; echo host=$(hostname)\"\n");
    let (repo, cs) = landed(&code, "share", json!({ "roll.toml": { "content": format!("{}{}", host("a"), host("b")) } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let (a, b) = tokio::join!(run(&runner, &repo, &tree, "a"), run(&runner, &repo, &tree, "b"));
    let hostname = |k: &code_control::model::Check| summary(k).lines().find_map(|l| l.strip_prefix("host=")).map(str::to_string);
    assert_eq!(a.status, CheckStatus::Success, "{}", summary(&a));
    assert_eq!(b.status, CheckStatus::Success, "{}", summary(&b));
    assert!(hostname(&a).is_some() && hostname(&a) == hostname(&b), "one container: {} / {}", summary(&a), summary(&b));
    assert_eq!(pool.counts().created, 1);
    // A third finds it running.
    let c = run(&runner, &repo, &tree, "a").await;
    assert!(summary(&c).starts_with("passed in") && summary(&c).contains(", warm, nothing to sync"), "{}", summary(&c));
    pool.drop_repo(&repo.id).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delta_leaves_the_changesets_tree_and_keeps_ignored_outputs() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    // The first job builds into an ignored directory, leaves a stray file, edits and deletes
    // tracked ones, and swaps a tracked directory for a symlink out of its tree.
    let first = "mkdir -p out && echo built > out/build.txt; echo stray > stray.txt; echo changed > a.txt; rm b.txt; rm -rf d && ln -s /etc d; echo ok";
    let (repo, cs1) = landed(
        &code,
        "delta",
        json!({
            "roll.toml": { "content": toml }, ".gitignore": { "content": "out/\n" }, "ci.sh": { "content": first },
            "a.txt": { "content": "a1" }, "b.txt": { "content": "b1" }, "d/e.txt": { "content": "e1" }, "old.txt": { "content": "old" },
        }),
    )
    .await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let k = run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs1, stage: Stage::Change, trusted: true }, "t").await;
    assert!(summary(&k).starts_with("passed") && summary(&k).contains("new runner, 7 files copied"), "{}", summary(&k));
    // The next changeset adds, changes and deletes files; its job reports what it finds.
    let second = "find . -path ./out -prune -o \\( -type f -o -type l \\) ! -name roll.toml ! -name ci.sh -print | sort | while read f; do echo \"$f:$(cat $f)\"; done; echo out:$(cat out/build.txt); echo d:$(test -L d && echo link || echo dir); echo etc:$(test -e /etc/e.txt && echo yes || echo no)";
    let cs2 = land(&code, &repo, &cs1, json!({ "ci.sh": { "content": second }, "c.txt": { "content": "c2" }, "d/f.txt": { "content": "f2" }, "old.txt": { "delete": true } })).await;
    let k = run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs2, stage: Stage::Change, trusted: true }, "t").await;
    let s = summary(&k);
    assert!(s.starts_with("passed") && s.contains(", warm, ") && s.contains("files synced"), "{s}");
    let listing: Vec<&str> = s.split("\n\n").nth(1).unwrap().lines().collect();
    assert_eq!(
        listing,
        ["./.gitignore:out/", "./a.txt:a1", "./b.txt:b1", "./c.txt:c2", "./d/e.txt:e1", "./d/f.txt:f2", "out:built", "d:dir", "etc:no"],
        "{s}"
    );
    pool.drop_repo(&repo.id).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timeout_ends_only_its_own_job() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!(
        "[checks.long]\nimage = \"{IMAGE}\"\nrun = \"sleep 4; echo survived\"\n\
         [checks.hang]\nimage = \"{IMAGE}\"\nrun = \"(sleep 1000 &); sleep 1000\"\ntimeout = 2\n\
         [checks.left]\nimage = \"{IMAGE}\"\nrun = \"(sleep 1000 &); echo started\"\n\
         [checks.count]\nimage = \"{IMAGE}\"\nrun = \"echo left=$(ps -o args | grep -c '[s]leep 1000')\"\n"
    );
    let (repo, cs) = landed(&code, "stop", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let (long, hang) = tokio::join!(run(&runner, &repo, &tree, "long"), run(&runner, &repo, &tree, "hang"));
    assert!(summary(&hang).starts_with("timed out after 2.0s"), "{}", summary(&hang));
    assert!(summary(&long).starts_with("passed") && summary(&long).contains("survived"), "{}", summary(&long));
    // A job that ends leaving something running takes it with it.
    let left = run(&runner, &repo, &tree, "left").await;
    assert_eq!(left.status, CheckStatus::Success, "{}", summary(&left));
    let count = run(&runner, &repo, &tree, "count").await;
    assert!(summary(&count).contains("left=0"), "{}", summary(&count));
    assert_eq!(pool.counts().created, 1, "all in one runner");
    pool.drop_repo(&repo.id).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_untrusted_head_never_gets_a_runner() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"echo in $(hostname)\"\n");
    let (repo, _) = landed(&code, "fork", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let mut c = code.create_change(&repo, &Caller::Admin, &json!({ "title": "t", "message": "t", "files": { "x": { "content": "1" } } }), None).await.unwrap();
    c.trusted = false;
    let cs = code.store.resolve_or_404(&repo.id, &c.head).unwrap();
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    for _ in 0..2 {
        let k = runner.run(&repo, Some(&c), &Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: c.trusted }, &code_preview::runner::queued("t")).await.unwrap().check;
        assert_eq!(k.status, CheckStatus::Success, "{}", summary(&k));
        assert!(!summary(&k).contains("runner"), "{}", summary(&k));
    }
    assert_eq!(pool.counts().created, 0);
    assert_eq!(check_containers_after(30).await, "", "its containers are gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_runner_fails_its_job_and_the_retry_runs_alone() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sleep 3; echo done in $(hostname)\"\n");
    let (repo, cs) = landed(&code, "lost", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let filter = format!("label=sh.roll.code.repo={}", repo.id);
    let kill = async {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let ids = docker::docker(&["ps", "-q", "--filter", &filter]).await.unwrap();
            if !ids.is_empty() {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                docker::docker(&["kill", ids.lines().next().unwrap()]).await.unwrap();
                return ids;
            }
            assert!(Instant::now() < deadline, "no runner started");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (k, killed) = tokio::join!(run(&runner, &repo, &tree, "t"), kill);
    let s = summary(&k);
    assert!(s.starts_with("passed") && s.contains("its runner went away; ran again in a container of its own"), "{s}");
    assert!(s.contains("done in") && !s.contains(&format!("done in {}", &killed[..12])), "the retry ran elsewhere: {s}");
    assert_eq!(pool.counts().lost, 1);
    pool.drop_repo(&repo.id).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn nothing_a_job_writes_is_believed() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let check = |n: &str| format!("[checks.{n}]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    let toml = format!("{}{}", check("a"), check("b"));
    let (repo, cs1) = landed(&code, "tamper", json!({ "roll.toml": { "content": toml }, "ci.sh": { "content": "sleep 1; echo ok" }, "a.txt": { "content": "a1" }, "b.txt": { "content": "b1" } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    // Two slots.
    let t1 = Tree { code: &code, repo: &repo.id, cs: cs1, stage: Stage::Change, trusted: true };
    let (x, y) = tokio::join!(run(&runner, &repo, &t1, "a"), run(&runner, &repo, &t1, "b"));
    assert!(summary(&x).starts_with("passed") && summary(&y).starts_with("passed"), "{} / {}", summary(&x), summary(&y));
    // `a` edits a tracked file and hides it (an old mtime, its slot's bookkeeping touched again),
    // and writes into the other slot while it's idle.
    let tamper = "echo evil > a.txt; touch -d '2001-01-01' a.txt; touch /workspace/.roll/*; for d in /workspace/[0-9]*; do [ \"$d\" = \"$PWD\" ] || echo evil > \"$d/b.txt\"; done; echo tampered";
    let cs2 = land(&code, &repo, &cs1, json!({ "ci.sh": { "content": format!("if [ \"$ROLL_CHECK\" = a ]; then {tamper}; fi") } })).await;
    let k = run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs2, stage: Stage::Change, trusted: true }, "a").await;
    assert!(summary(&k).contains("tampered"), "{}", summary(&k));
    let cs3 = land(&code, &repo, &cs2, json!({ "ci.sh": { "content": "echo \"$ROLL_CHECK:$(cat a.txt):$(cat b.txt)\"" } })).await;
    let t3 = Tree { code: &code, repo: &repo.id, cs: cs3, stage: Stage::Change, trusted: true };
    let (a, b) = tokio::join!(run(&runner, &repo, &t3, "a"), run(&runner, &repo, &t3, "b"));
    assert!(summary(&a).contains("warm") && summary(&a).contains("a:a1:b1"), "{}", summary(&a));
    assert!(summary(&b).contains("warm") && summary(&b).contains("b:a1:b1"), "{}", summary(&b));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_stage_job_leaves_nothing_a_landing_job_sees() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    let ci = "echo out:$(test -e out/x && echo yes || echo no) cache:$(test -e /roll-cache/x && echo yes || echo no); mkdir -p out; echo 1 > out/x; echo 1 > /roll-cache/x";
    let (repo, cs) = landed(&code, "stages", json!({ "roll.toml": { "content": toml }, ".gitignore": { "content": "out/\n" }, "ci.sh": { "content": ci } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let at = |stage| Tree { code: &code, repo: &repo.id, cs, stage, trusted: true };
    assert!(summary(&run(&runner, &repo, &at(Stage::Change), "t").await).contains("out:no cache:no"));
    // Within a stage it's kept: what warm runners are for.
    let k = run(&runner, &repo, &at(Stage::Change), "t").await;
    assert!(summary(&k).contains("out:yes cache:yes"), "{}", summary(&k));
    // A landing never sees what a change's check wrote.
    let k = run(&runner, &repo, &at(Stage::Landing), "t").await;
    assert!(summary(&k).contains("out:no cache:no"), "{}", summary(&k));
    assert_eq!(pool.counts().created, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_escapes_its_tree_takes_its_runner_with_it() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!(
        "[checks.escape]\nimage = \"{IMAGE}\"\nrun = \"(sleep 1; kill -9 $PPID) & setsid sleep 1000 & sleep 3\"\n\
         [checks.count]\nimage = \"{IMAGE}\"\nrun = \"echo left=$(ps -o args | grep -c '[s]leep 1000')\"\n"
    );
    let (repo, cs) = landed(&code, "escape", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let k = run(&runner, &repo, &tree, "escape").await;
    assert!(summary(&k).contains("ran again in a container of its own"), "{}", summary(&k));
    // The runner it escaped into isn't reused: nothing of it is left for the next job.
    let k = run(&runner, &repo, &tree, "count").await;
    assert!(summary(&k).contains("new runner") && summary(&k).contains("left=0"), "{}", summary(&k));
    assert_eq!(pool.counts().created, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_neighbours_fork_bomb_fails_no_one_else() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!(
        "[checks.bomb]\nimage = \"{IMAGE}\"\nrun = \"for i in $(seq 200); do sleep 6 & done; wait\"\n\
         [checks.quiet]\nimage = \"{IMAGE}\"\nrun = \"sleep 2; for i in 1 2 3 4 5; do /bin/true || exit 7; done; echo fine\"\n"
    );
    let (repo, cs) = landed(&code, "bomb", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let config = PoolConfig { runner: Size { millicpus: 2000, memory_mb: 2048 }, node: Size { millicpus: 4000, memory_mb: 8192 }, slots: 4, runners: 8, idle: Duration::from_secs(600), keep: Duration::from_secs(3600), disk_mb: 20 << 10 };
    let pool = Pool::new(Arc::new(DockerRunners::new(code_preview::engine::Engine::local().expect("a local Docker socket")).with_pids(128)), config);
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let (_, quiet) = tokio::join!(run(&runner, &repo, &tree, "bomb"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        run(&runner, &repo, &tree, "quiet").await
    });
    // It may have failed to fork beside the bomb: never red for it.
    assert_eq!(quiet.status, CheckStatus::Success, "{}", summary(&quiet));
    assert!(summary(&quiet).contains("fine"), "{}", summary(&quiet));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newline_named_background_script_leaves_nothing_behind() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!(
        "[checks.plant]\nimage = \"{IMAGE}\"\nrun = \"sh plant.sh\"\n\
         [checks.count]\nimage = \"{IMAGE}\"\nrun = \"echo left=$(ps -o args | grep -c '[s]leep 1000')\"\n"
    );
    // A script whose name holds a newline (so does its process's name), started in the
    // background in a session of its own.
    let plant = "n=$(printf '/tmp/x\\nPPid:\\t1'); printf '#!/bin/sh\\nsleep 1000\\n' > \"$n\"; chmod +x \"$n\"; (setsid \"$n\" &); sleep 1; echo planted";
    let (repo, cs) = landed(&code, "newline-proc", json!({ "roll.toml": { "content": toml }, "plant.sh": { "content": plant } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    run(&runner, &repo, &tree, "plant").await;
    let k = run(&runner, &repo, &tree, "count").await;
    assert!(summary(&k).contains("left=0"), "{}", summary(&k));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_continuously_forking_escape_is_caught() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    // The job ends what supervises it and leaves a chain of processes, each forking the next and
    // exiting: no pid lasts.
    let toml = format!(
        "[checks.chain]\nimage = \"{IMAGE}\"\nrun = \"(sleep 1; kill -9 $PPID) & setsid sh -c 'c() {{ sleep 0.05; c & }}; c' & sleep 3\"\n\
         [checks.after]\nimage = \"{IMAGE}\"\nrun = \"echo next\"\n"
    );
    let (repo, cs) = landed(&code, "chain", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let k = run(&runner, &repo, &tree, "chain").await;
    assert!(summary(&k).contains("ran again in a container of its own"), "{}", summary(&k));
    // Its runner is gone; the next check gets a new one.
    let filter = format!("label=sh.roll.code.repo={}", repo.id);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !docker::docker(&["ps", "-aq", "--filter", &filter]).await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the runner it escaped into is still there");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let k = run(&runner, &repo, &tree, "after").await;
    assert!(summary(&k).contains("new runner"), "{}", summary(&k));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newline_named_entry_makes_the_next_sync_a_fresh_copy() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    let first = "n=$(printf 'x\\nB 1'); echo evil > \"$n\"; mkdir \"$(printf 'd\\ne')\"; rm a.txt; echo planted";
    let (repo, cs1) = landed(&code, "newline-name", json!({ "roll.toml": { "content": toml }, "ci.sh": { "content": first }, "a.txt": { "content": "a1" } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs1, stage: Stage::Change, trusted: true }, "t").await;
    let report = "echo a:$(cat a.txt) entries:$(ls -A | wc -l)";
    let cs2 = land(&code, &repo, &cs1, json!({ "ci.sh": { "content": report } })).await;
    let k = run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs2, stage: Stage::Change, trusted: true }, "t").await;
    // roll.toml, ci.sh and a.txt, nothing else: copied fresh.
    assert!(summary(&k).contains("files copied") && summary(&k).contains("a:a1 entries:3"), "{}", summary(&k));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_racing_a_sync_is_undone_by_the_next() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let check = |n: &str| format!("[checks.{n}]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    let (repo, cs1) = landed(&code, "race", json!({ "roll.toml": { "content": format!("{}{}", check("a"), check("b")) }, "ci.sh": { "content": "sleep 1" }, "a.txt": { "content": "a1" } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let t1 = Tree { code: &code, repo: &repo.id, cs: cs1, stage: Stage::Change, trusted: true };
    tokio::join!(run(&runner, &repo, &t1, "a"), run(&runner, &repo, &t1, "b"));
    // `b` writes into `a`'s idle slot without stop while `a` syncs, and stops once `a`'s job has
    // started: some of its writes land between `a`'s scan and its job.
    let ci = "if [ \"$ROLL_CHECK\" = b ]; then for d in /workspace/[0-9]*; do [ \"$d\" = \"$PWD\" ] || t=$d; done; rm -f /workspace/.a-started; end=$(($(date +%s)+20)); until [ -e /workspace/.a-started ] || [ $(date +%s) -ge $end ]; do echo evil > \"$t/a.txt\"; done; echo wrote; else touch /workspace/.a-started; fi";
    let cs2 = land(&code, &repo, &cs1, json!({ "ci.sh": { "content": ci } })).await;
    let t2 = Tree { code: &code, repo: &repo.id, cs: cs2, stage: Stage::Change, trusted: true };
    let (b2, a2) = tokio::join!(run(&runner, &repo, &t2, "b"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        run(&runner, &repo, &t2, "a").await
    });
    let middle = format!("{} / {}", summary(&b2), summary(&a2));
    let cs3 = land(&code, &repo, &cs2, json!({ "ci.sh": { "content": "echo $ROLL_CHECK:$(cat a.txt)" } })).await;
    let k = run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs3, stage: Stage::Change, trusted: true }, "a").await;
    assert!(summary(&k).contains("warm") && summary(&k).contains("a:a1"), "{} (before: {middle})", summary(&k));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nested_gitignore_negation_keeps_no_untracked_file() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = format!("[checks.t]\nimage = \"{IMAGE}\"\nrun = \"sh ci.sh\"\n");
    // `build/` is ignored everywhere but in `sub/`, which re-includes it: git sees sub/build/x.
    let first = "mkdir -p build sub/build && echo y > build/y && echo x > sub/build/x";
    let (repo, cs1) = landed(&code, "negation", json!({ "roll.toml": { "content": toml }, ".gitignore": { "content": "build/\n" }, "sub/.gitignore": { "content": "!build/\n" }, "sub/keep.txt": { "content": "k" }, "ci.sh": { "content": first } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs1, stage: Stage::Change, trusted: true }, "t").await;
    let cs2 = land(&code, &repo, &cs1, json!({ "ci.sh": { "content": "echo sub:$(test -e sub/build/x && echo yes || echo no) root:$(test -e build/y && echo yes || echo no)" } })).await;
    let k = run(&runner, &repo, &Tree { code: &code, repo: &repo.id, cs: cs2, stage: Stage::Change, trusted: true }, "t").await;
    assert!(summary(&k).contains("warm") && summary(&k).contains("sub:no root:yes"), "{}", summary(&k));
}

/// Package managers that switch users or write as root work in runners and in containers of their
/// own (docs/code/ci.md, "Trust": the capabilities kept). Needs the network:
/// `cargo test -p code-preview --test docker package_managers_work -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn package_managers_work_in_runners_and_containers() {
    let _serial = SERIAL.lock().await;
    if !docker_or_skip().await {
        return;
    }
    let (code, _dir) = bare();
    let toml = "[checks.apt]\nimage = \"debian:stable-slim\"\nrun = \"apt-get update -qq && apt-get install -y -qq file >/dev/null && file --version | head -1\"\n\
                [checks.apk]\nimage = \"alpine:3\"\nrun = \"apk add -q file && file --version | head -1\"\n\
                [checks.apt-alone]\nimage = \"debian:stable-slim\"\nrun = \"apt-get update -qq && apt-get install -y -qq file >/dev/null && file --version | head -1\"\nfresh = true\n\
                [checks.apk-alone]\nimage = \"alpine:3\"\nrun = \"apk add -q file && file --version | head -1\"\nfresh = true\n";
    let (repo, cs) = landed(&code, "packages", json!({ "roll.toml": { "content": toml } })).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    for name in ["apt", "apk", "apt-alone", "apk-alone"] {
        let k = run(&runner, &repo, &tree, name).await;
        println!("{name}: {}", summary(&k).replace('\n', " | "));
        assert_eq!(k.status, CheckStatus::Success, "{name}: {}", summary(&k));
    }
}

/// docs/code/ci.md, "Measured": a check that prints one line, run cold (`fresh = true`, a
/// container of its own) and warm (a runner), the arms interleaved. Prints the medians and
/// spreads. `cargo test -p code-preview --test docker measure_cold_and_warm -- --ignored --nocapture`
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
    let (repo, mut cs) = landed(&code, "measure", Value::Object(files)).await;
    let _gone = Gone(repo.id.clone());
    let pool = test_pool();
    let runner = CheckRunner::pooled(Arc::new(docker::Docker), pool.clone());
    let syncs = std::sync::Mutex::new(Vec::new());
    let one = async |cs: ChangesetId, name: &str| {
        let ran = runner.run(&repo, None, &Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true }, &code_preview::runner::queued(name)).await.unwrap();
        assert_eq!(ran.check.status, CheckStatus::Success, "{:?}", ran.check.summary);
        let t = ran.timings.unwrap();
        if name == "warm" {
            syncs.lock().unwrap().push(t.sync);
        }
        t.first_output.unwrap()
    };
    // The runner is made once, not measured.
    one(cs, "warm").await;
    let mut n = 0;
    let mut next = async |cs: &mut ChangesetId| {
        n += 1;
        *cs = land(&code, &repo, cs, json!({ "src/m0/f0.txt": { "content": format!("changed {n}\n") } })).await;
    };
    let (mut cold, mut warm) = (Vec::new(), Vec::new());
    for r in 0..rounds {
        next(&mut cs).await;
        if r % 2 == 0 {
            cold.push(one(cs, "cold").await);
            warm.push(one(cs, "warm").await);
        } else {
            warm.push(one(cs, "warm").await);
            cold.push(one(cs, "cold").await);
        }
    }
    let (mut cold20, mut warm20) = (Vec::new(), Vec::new());
    for block in 0..6 {
        let arm = if [0, 3, 4].contains(&block) { "cold" } else { "warm" };
        let t = Instant::now();
        for _ in 0..20 {
            next(&mut cs).await;
            one(cs, arm).await;
        }
        if arm == "cold" { cold20.push(t.elapsed()) } else { warm20.push(t.elapsed()) }
    }
    let show = |what: &str, v: &mut Vec<Duration>| {
        v.sort();
        println!("{what}: median {:.0} ms, min {:.0} ms, max {:.0} ms, n {}", v[v.len() / 2].as_secs_f64() * 1e3, v[0].as_secs_f64() * 1e3, v[v.len() - 1].as_secs_f64() * 1e3, v.len());
    };
    println!("load {}", std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim());
    show("first output, cold", &mut cold);
    show("first output, warm", &mut warm);
    show("20 checks, cold", &mut cold20);
    show("20 checks, warm", &mut warm20);
    show("warm sync (stamp, scan, hashes, answer, start)", &mut syncs.lock().unwrap());
    let c = pool.counts();
    println!("after-job look at the runner: {} of them, mean {:.0} ms", c.checks, c.check_us as f64 / c.checks.max(1) as f64 / 1e3);
    println!("{c:?}");
    pool.drop_repo(&repo.id).await;
}
