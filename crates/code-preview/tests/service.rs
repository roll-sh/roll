//! What triggers checks and previews, with a fake runner (no Docker): checks on every change
//! head with stale results dropped, post-merge runs that coalesce, `broken-main` items opening
//! once and closing on green, a broken roll.toml, repos without roll.toml, previews created and
//! removed with their change, checks resumed after a restart, and roll CI's decisions (a tree
//! the queue tested, paths, rules from main, reuse, deferring).

use async_trait::async_trait;
use code_control::model::{Change, Check, CheckStatus, DecisionKind, Preview, PreviewState, RepoRow};
use code_control::{Code, Config, PreviewBackend, Ran, Runner, Tree};
use code_preview::Service;
use parking_lot::Mutex;
use pg_storage::{Objects, StorageConfig};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOML: &str = "[checks.test]\nimage = \"busybox\"\nrun = \"true\"\n";

/// Plans one check, `test`. A run fails when the tree's `status` file says `fail`, sleeps for the
/// milliseconds in `delay`, and records which change it ran for and the tree's `n`.
#[derive(Default)]
struct FakeRunner {
    plans: Mutex<usize>,
    runs: Mutex<Vec<(Option<String>, String)>>,
    /// roll's runner can't run anything (an `Err` from `run`).
    broken: std::sync::atomic::AtomicBool,
}

async fn read(tree: &Tree<'_>, name: &str) -> String {
    String::from_utf8_lossy(&tree.read(name).await.unwrap().unwrap_or_default()).trim().to_string()
}

#[async_trait]
impl Runner for FakeRunner {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        *self.plans.lock() += 1;
        // A roll.toml the runner can't use: a failed check, as the real runner plans it.
        if read(tree, "roll.toml").await.contains("broken-config") {
            let summary = Some("roll.toml: unknown key `broken-config`".to_string());
            return Ok(vec![Check { name: "roll.toml".into(), status: CheckStatus::Failure, source: "runner".into(), url: None, summary, started_at: None, finished_at: None, decision: None, diagnosis: None }]);
        }
        let queued = |name: &str| Check { name: name.into(), status: CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None };
        let mut plan = vec![queued("test")];
        if read(tree, "roll.toml").await.contains("[checks.lint]") {
            plan.push(queued("lint"));
        }
        Ok(plan)
    }

    async fn run(&self, _repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check) -> anyhow::Result<Ran> {
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("couldn't pull the image");
        }
        // `lint` can't be run by roll's runner while the tree has `lint-broken`.
        if check.name == "lint" {
            if !read(tree, "lint-broken").await.is_empty() {
                anyhow::bail!("couldn't pull lint's image");
            }
            return Ok(Check { status: CheckStatus::Success, summary: Some("ok".into()), ..check.clone() }.into());
        }
        // The registry says the check's image doesn't exist: the runner reports `Spec` about it.
        if read(tree, "unrunnable").await == "image" {
            let k = Check { status: CheckStatus::Failure, summary: Some("manifest unknown".into()), ..check.clone() };
            return Ok(Ran::couldnt_run(k, code_control::Cause::Spec, Some(code_control::About::Image)));
        }
        if let Ok(ms) = read(tree, "delay").await.parse::<u64>() {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        let n = read(tree, "n").await;
        self.runs.lock().push((change.map(|c| c.id.clone()), n));
        let fail = read(tree, "status").await == "fail";
        Ok(Check {
            status: if fail { CheckStatus::Failure } else { CheckStatus::Success },
            summary: Some(if fail { "boom: 1 failed".into() } else { "ok".into() }),
            ..check.clone()
        }
        .into())
    }
}

#[derive(Default)]
struct FakePreviews {
    created: Mutex<Vec<String>>,
    deleted: Mutex<Vec<String>>,
}

#[async_trait]
impl PreviewBackend for FakePreviews {
    async fn create(&self, _repo: &RepoRow, change: &Change, _dir: &Path) -> anyhow::Result<Preview> {
        self.created.lock().push(change.id.clone());
        Ok(Preview { state: PreviewState::Sleeping, url: Some("http://p".into()), postgres: None, redis: None, error: None, created_at: 1, environment: None })
    }
    async fn delete(&self, _repo: &RepoRow, change: &Change) -> anyhow::Result<()> {
        self.deleted.lock().push(change.id.clone());
        Ok(())
    }
}

struct App {
    code: Arc<Code>,
    runner: Arc<FakeRunner>,
    repo: RepoRow,
    _dir: tempfile::TempDir,
}

/// roll code with acme/web (roll.toml landed) and, if `start`, the service following it.
async fn app(start: bool, toml: &str) -> App {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let mut config = Config::local(dir.path().to_path_buf());
    // roll's own failures are tried again quickly here.
    config.ci_retry = code_control::ci::Retry { first: Duration::from_millis(50), attempts: 2, probe: Duration::from_millis(200) };
    let code = Code::open(config, objects).unwrap();
    let runner = Arc::new(FakeRunner::default());
    code.create_owner(&code_control::Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&code_control::Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    if start {
        Service::new(code.clone(), runner.clone()).start();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let a = App { code, runner, repo, _dir: dir };
    if !toml.is_empty() {
        a.land(json!({ "roll.toml": { "content": toml }, "status": { "content": "pass" }, "src/main": { "content": "main" } })).await;
    }
    a
}

impl App {
    async fn land(&self, files: Value) -> Value {
        self.code.land_api(&self.repo, &code_control::Caller::Admin, &serde_json::from_value(json!({ "message": "m", "files": files })).unwrap(), None, false).await.unwrap()
    }

    async fn change(&self, files: Value) -> Change {
        self.code.create_change(&self.repo, &code_control::Caller::Admin, &json!({ "title": "c", "message": "c", "files": files }), None).await.unwrap()
    }

    fn get(&self, id: &str) -> Change {
        self.code.change_or_404(id).unwrap()
    }

    fn broken(&self) -> Vec<code_control::model::WorkItem> {
        self.code.db.work_items(&self.repo.id, None, Some("broken-main"), 50).unwrap()
    }

    fn main_runs(&self) -> Vec<String> {
        self.runner.runs.lock().iter().filter(|(c, _)| c.is_none()).map(|(_, n)| n.clone()).collect()
    }

    fn runs(&self) -> usize {
        self.runner.runs.lock().len()
    }

    /// The repo as it is now (its land policy).
    fn repo(&self) -> RepoRow {
        self.code.repo_by_id(&self.repo.id).unwrap()
    }

    /// Land through the merge queue, tested by the same fake runner.
    async fn queue(&self) {
        self.code.set_runner(self.runner.clone());
        self.code.update_repo(&code_control::Caller::Admin, "acme", "web", &json!({ "land_policy": "queue" })).await.unwrap();
        self.code.start_queues().unwrap();
    }

    async fn enqueue(&self, c: &Change) {
        self.code.enqueue(&self.repo(), &self.get(&c.id), code_control::model::Lane::Normal, &code_control::Caller::Admin).await.unwrap();
    }

    fn landed(&self, c: &Change) -> Option<()> {
        (self.get(&c.id).state == code_control::model::ChangeState::Landed).then_some(())
    }

    /// The post-merge run of main's head finished green (its decisions and history kept).
    fn main_green(&self) -> Option<()> {
        let head = code_control::cs_id(&self.code.head(&self.repo).unwrap()?);
        (self.code.db.repo_queue(&self.repo.id).unwrap().last_green.as_deref() == Some(head.as_str())).then_some(())
    }

    /// The default branch's last pass of `test`, as roll CI recorded it.
    fn last_main_pass(&self) -> Option<String> {
        let settings = code_control::settings::Settings::default();
        let v = self.code.ci_view(&self.repo, &settings).unwrap();
        v["checks"].as_array()?.iter().find(|k| k["name"] == "test")?["last_main_pass"].as_str().map(str::to_string)
    }

    fn check(&self, c: &Change) -> Option<Check> {
        self.get(&c.id).checks.into_iter().find(|k| k.name == "test" && k.status.finished())
    }
}

fn decided(k: &Check) -> DecisionKind {
    k.decision.as_ref().map(|d| d.kind).unwrap_or_else(|| panic!("{k:?} has no decision"))
}

async fn until<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn change_checks_run_and_stale_heads_are_dropped() {
    let a = app(true, TOML).await;
    let c = a.change(json!({ "x": { "content": "1" } })).await;
    let done = until("the change's check", 10, || a.get(&c.id).checks.into_iter().find(|k| k.status == CheckStatus::Success)).await;
    assert_eq!(done.name, "test");
    assert_eq!(done.source, "runner");
    assert_eq!(done.summary.as_deref(), Some("ok"));
    assert!(done.started_at.is_some() && done.finished_at.is_some());

    // A slow failing revision, then a quick passing one: the slow result arrives for a head the
    // change has left, and is dropped.
    let slow = json!({ "changeset": null, "message": "slow", "files": { "status": { "content": "fail" }, "delay": { "content": "1500" } } });
    let c2 = a.code.revise_change(&a.repo, &code_control::Caller::Admin, &a.get(&c.id), &slow).await.unwrap();
    until("the slow run to start", 10, || (a.get(&c.id).checks.first().map(|k| k.status) == Some(CheckStatus::Running)).then_some(())).await;
    let fast = json!({ "message": "fast", "files": { "status": { "content": "pass" }, "delay": { "content": "0" } } });
    let c3 = a.code.revise_change(&a.repo, &code_control::Caller::Admin, &c2, &fast).await.unwrap();
    assert_eq!(c3.revision, 3);
    until("the fast run", 10, || (a.get(&c.id).checks.first().map(|k| k.status) == Some(CheckStatus::Success)).then_some(())).await;
    // The slow run ends after the fast one: then its result has somewhere to go, and goes nowhere.
    until("the slow run to end", 10, || (a.runner.runs.lock().iter().filter(|(id, _)| id.as_deref() == Some(c.id.as_str())).count() == 3).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let checks = a.get(&c.id).checks;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status, CheckStatus::Success, "the stale failure didn't overwrite the current head's result");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_merge_opens_one_broken_main_item_and_closes_it_on_green() {
    let a = app(true, TOML).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    assert!(a.broken().is_empty(), "green main opens nothing");

    a.land(json!({ "status": { "content": "fail" }, "n": { "content": "1" } })).await;
    let item = until("a broken-main item", 10, || a.broken().into_iter().next()).await;
    assert_eq!(item.priority, 0);
    assert_eq!(item.labels, ["broken-main"]);
    assert!(item.title.starts_with("main broken at cs_") && item.title.ends_with("(test)"), "{}", item.title);
    assert!(item.body.contains("boom: 1 failed") && item.body.contains("Landed: m"), "{}", item.body);

    // Bisected to the landing that broke it, with a revert waiting for someone to land it.
    assert!(item.body.contains("Bisected to `cs_"), "{}", item.body);
    // The revert is opened right after the item says so.
    let revert = until("a revert change", 10, || a.code.db.changes(&a.repo.id, None, 50).unwrap().into_iter().find(|c| c.title == "Revert: m")).await;
    assert_eq!(revert.state, code_control::model::ChangeState::Open);
    assert_eq!(revert.work_item.as_deref(), Some(item.id.as_str()));
    assert_eq!(a.code.work_or_404(&item.id).unwrap().state, code_control::model::WorkState::Open, "still claimable");

    // Still failing: no second item.
    a.land(json!({ "n": { "content": "2" } })).await;
    until("the second failing run", 10, || (a.main_runs().len() >= 3).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(a.broken().len(), 1);

    // Green again: the item closes itself.
    a.land(json!({ "status": { "content": "pass" }, "n": { "content": "3" } })).await;
    until("the item to close", 10, || (a.broken()[0].state == code_control::model::WorkState::Done).then_some(())).await;
    assert!(a.broken()[0].body.contains("Checks pass again"));
    assert_eq!(a.get(&revert.id).state, code_control::model::ChangeState::Closed, "the unneeded revert is closed");

    // Broken again: a new item. An agent claims it; green doesn't take it away from them.
    a.land(json!({ "status": { "content": "fail" }, "n": { "content": "4" } })).await;
    until("a new item", 10, || (a.broken().len() == 2).then_some(())).await;
    let claimed = a.code.claim(&a.repo, &json!({ "agent": "fixer", "labels": ["broken-main"] })).unwrap().unwrap();
    a.land(json!({ "status": { "content": "pass" }, "n": { "content": "5" } })).await;
    until("the green run", 10, || a.main_runs().contains(&"5".to_string()).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let w = a.code.work_or_404(&claimed.id).unwrap();
    assert_eq!(w.state, code_control::model::WorkState::Claimed);
    assert_eq!(w.claimed_by.as_deref(), Some("fixer"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_broken_roll_toml_breaks_main_and_no_roll_toml_runs_nothing() {
    let a = app(true, "").await;
    let c = a.change(json!({ "x": { "content": "1" } })).await;
    a.land(json!({ "y": { "content": "1" } })).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(*a.runner.plans.lock(), 0, "without roll.toml nothing is materialized or planned");
    assert!(a.get(&c.id).checks.is_empty());

    a.land(json!({ "roll.toml": { "content": "broken-config = 1\n" } })).await;
    let item = until("a broken-main item", 10, || a.broken().into_iter().next()).await;
    assert!(item.title.contains("(roll.toml)"), "{}", item.title);
    assert!(item.body.contains("unknown key"), "{}", item.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn previews_follow_their_change() {
    let toml = format!("{TOML}\n[preview]\nimage = \"busybox\"\nrun = \"httpd -f -p $PORT\"\nport = 8080\n");
    let a = app(false, &toml).await;
    let previews = Arc::new(FakePreviews::default());
    a.code.set_preview_backend(previews.clone());
    Service::new(a.code.clone(), a.runner.clone()).start();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let c = a.change(json!({ "x": { "content": "1" } })).await;
    until("an automatic preview", 10, || (previews.created.lock().as_slice() == [c.id.clone()]).then_some(())).await;
    until("the preview on the change", 10, || a.get(&c.id).preview).await;
    let landed = a.code.land_change(&a.repo, &code_control::Caller::Admin, &a.get(&c.id), false, code_control::model::Lane::Normal).await.unwrap();
    assert_eq!(landed["status"], "landed");
    until("the preview to go", 10, || (previews.deleted.lock().as_slice() == [c.id.clone()]).then_some(())).await;
    until("the change without a preview", 10, || a.get(&c.id).preview.is_none().then_some(())).await;

    // Closing does the same; `auto = false` creates nothing.
    let c2 = a.change(json!({ "x2": { "content": "1" } })).await;
    until("a second preview", 10, || (previews.created.lock().len() == 2).then_some(())).await;
    until("the preview on the change", 10, || a.get(&c2.id).preview).await;
    a.code.close_change(&a.get(&c2.id)).unwrap();
    until("the second preview to go", 10, || (previews.deleted.lock().len() == 2).then_some(())).await;
    a.land(json!({ "roll.toml": { "content": format!("{toml}auto = false\n") } })).await;
    let c3 = a.change(json!({ "x3": { "content": "1" } })).await;
    until("c3's checks", 10, || a.get(&c3.id).checks.iter().any(|k| k.status == CheckStatus::Success).then_some(())).await;
    assert_eq!(previews.created.lock().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_checks_resume_after_a_restart() {
    let a = app(false, TOML).await;
    let interrupted = a.change(json!({ "x": { "content": "1" }, "n": { "content": "i" } })).await;
    let finished = a.change(json!({ "y": { "content": "1" }, "n": { "content": "f" } })).await;
    let external = a.change(json!({ "z": { "content": "1" }, "n": { "content": "e" } })).await;
    let runner_check = |status| Check { name: "test".into(), status, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None };
    a.code.put_check(&interrupted, None, &runner_check(CheckStatus::Running)).unwrap();
    a.code.put_check(&finished, None, &runner_check(CheckStatus::Success)).unwrap();
    a.code.report_check(&external, &json!({ "name": "ci", "status": "running" })).unwrap();

    Service::new(a.code.clone(), a.runner.clone()).recover();
    until("the interrupted change's check", 10, || {
        a.get(&interrupted.id).checks.iter().any(|k| k.name == "test" && k.status == CheckStatus::Success).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ran: Vec<String> = a.runner.runs.lock().iter().filter(|(c, _)| c.is_some()).map(|(_, n)| n.clone()).collect();
    assert_eq!(ran, ["i"], "finished checks and external checks aren't re-run");
    // The default branch's head wasn't checked green before the restart: it runs again.
    until("the default branch's head checked", 10, || a.main_green()).await;
    assert_eq!(a.main_runs().len(), 1, "{:?}", a.main_runs());
    assert_eq!(a.get(&external.id).checks[0].status, CheckStatus::Running, "an external check is the reporter's to finish");
}

/// A pull request from a fork is code from someone without write access: roll doesn't run its
/// checks (or start its preview) on its own; the trusted change next to it still runs. Approved,
/// it runs; a queued change's checks run as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approved_fork_changes_and_queued_changes_run_their_checks() {
    let a = app(true, TOML).await;
    let input = json!({ "title": "from a fork", "message": "fork", "files": { "x": { "content": "1" }, "n": { "content": "fork" } } });
    let fork = a.code.create_change_as(&a.repo, &code_control::Caller::Admin, &input, None, false).await.unwrap();
    assert!(!fork.trusted);
    let ours = a.change(json!({ "x": { "content": "2" }, "n": { "content": "ours" } })).await;
    assert!(ours.trusted);
    until("the trusted change's check", 10, || a.get(&ours.id).checks.into_iter().find(|k| k.status == CheckStatus::Success)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(a.get(&fork.id).checks.is_empty(), "{:?}", a.get(&fork.id).checks);
    assert!(a.runner.runs.lock().iter().all(|(_, n)| n != "fork"), "the fork's tree ran");
    a.code.approve_run(&a.repo, &code_control::Caller::Admin, &fork).unwrap();
    until("the approved fork's check", 10, || a.get(&fork.id).checks.into_iter().find(|k| k.status == CheckStatus::Success)).await;
    assert!(a.runner.runs.lock().iter().any(|(_, n)| n == "fork"));

    // A queued change's checks run as well (and their results stay with it).
    let c = a.change(json!({ "x": { "content": "q" } })).await;
    a.code.enqueue(&a.repo, &c, code_control::model::Lane::Normal, &code_control::Caller::Admin).await.unwrap();
    until("the queued change's check", 10, || a.get(&c.id).checks.into_iter().find(|k| k.status == CheckStatus::Success)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_revert_undoes_the_change_that_broke_main() {
    let toml = format!("{TOML}[main]\nauto_revert = true\n");
    let a = app(true, &toml).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    a.land(json!({ "other": { "content": "1" } })).await;
    until("the second green run", 10, || (a.main_runs().len() >= 2).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    a.land(json!({ "status": { "content": "fail" }, "n": { "content": "breaks" } })).await;
    let item = until("a broken-main item", 10, || a.broken().into_iter().next()).await;
    let revert = until("the revert to land", 10, || {
        a.code.db.changes(&a.repo.id, None, 50).unwrap().into_iter().find(|c| c.title == "Revert: m" && c.state == code_control::model::ChangeState::Landed)
    })
    .await;
    assert_eq!(revert.author, "roll");
    let head = a.code.head(&a.repo).unwrap().unwrap();
    let status = a.code.store.read_file(&a.repo.id, &head, "status").await.unwrap().unwrap();
    assert_eq!(&status.data[..], b"pass", "main is back to passing");
    assert!(a.code.store.read_file(&a.repo.id, &head, "other").await.unwrap().is_some(), "only the culprit was reverted");
    until("the item to finish", 10, || (a.code.work_or_404(&item.id).unwrap().state == code_control::model::WorkState::Done).then_some(())).await;
}

// ── checks in warm runners, with a fake backend (no Docker) ──

/// Runners that run nothing: a job's `run` is how many milliseconds it takes, its tree's
/// `status` file whether it fails. Records what the pool asks of it.
#[derive(Default)]
struct FakeRunners {
    calls: Mutex<Vec<String>>,
    running: Arc<std::sync::atomic::AtomicUsize>,
    most: std::sync::atomic::AtomicUsize,
    /// The next job's runner goes away under it.
    lose: std::sync::atomic::AtomicBool,
    /// Stops aren't confirmed.
    unstoppable: std::sync::atomic::AtomicBool,
    /// Releases wait until this is false again.
    hold: std::sync::atomic::AtomicBool,
    held: tokio::sync::Notify,
}

#[async_trait]
impl code_preview::pool::Backend for FakeRunners {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn create(&self, name: &str, _key: &code_preview::pool::Key, _size: code_preview::pool::Size) -> anyhow::Result<()> {
        self.calls.lock().push(format!("create {name}"));
        Ok(())
    }
    async fn wake(&self, name: &str) -> anyhow::Result<()> {
        self.calls.lock().push(format!("wake {name}"));
        Ok(())
    }
    async fn sleep(&self, name: &str) -> anyhow::Result<()> {
        self.calls.lock().push(format!("sleep {name}"));
        Ok(())
    }
    async fn remove(&self, name: &str) {
        self.calls.lock().push(format!("remove {name}"));
    }
    async fn adopt(&self) -> Vec<(String, code_preview::pool::Key, code_preview::pool::Size)> {
        Vec::new()
    }
    async fn start(&self, _runner: &str, _slot: usize, tree: &Tree<'_>, job: &code_preview::pool::PoolJob) -> anyhow::Result<code_preview::pool::Started> {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.running.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(now, SeqCst);
        let ms: u64 = job.run.parse().unwrap_or(0);
        let fail = read(tree, "status").await == "fail";
        // A runner that goes away kills what runs in it.
        let killed = self.lose.load(SeqCst);
        let (tx, output) = tokio::sync::mpsc::channel(4);
        tx.send(bytes::Bytes::from_static(b"in a runner\n")).await.unwrap();
        let running = self.running.clone();
        let exit = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            drop(tx);
            running.fetch_sub(1, SeqCst);
            Ok(code_preview::pool::Exit { code: if killed { 137 } else if fail { 1 } else { 0 }, clean: !killed })
        });
        Ok(code_preview::pool::Started { synced: code_preview::pool::Synced { kind: code_preview::pool::SyncKind::Delta, files: 2 }, output, exit })
    }
    async fn stop(&self, _runner: &str, _slot: usize) -> bool {
        !self.unstoppable.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn release(&self, _runner: &str, _slot: usize) -> code_preview::pool::After {
        while self.hold.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = tokio::time::timeout(Duration::from_millis(50), self.held.notified()).await;
        }
        code_preview::pool::After { limit: Some(false), gone: self.lose.swap(false, std::sync::atomic::Ordering::SeqCst), stray: false }
    }
}

/// Containers of their own that pass at once, counted.
#[derive(Default)]
struct FakeIsolation {
    runs: Mutex<usize>,
    /// What preparing a container fails with, as Docker would say it.
    fail: Mutex<Option<String>>,
}

#[async_trait]
impl code_preview::Isolation for FakeIsolation {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn prepare(&self, _job: &code_preview::Job, _tree: &Path) -> anyhow::Result<()> {
        *self.runs.lock() += 1;
        match self.fail.lock().clone() {
            Some(e) => anyhow::bail!("{e}"),
            None => Ok(()),
        }
    }
    async fn attach(&self, _name: &str, tail: Arc<Mutex<code_preview::docker::Tail>>) -> anyhow::Result<i32> {
        tail.lock().push(b"alone\n");
        Ok(0)
    }
    async fn start(&self, _name: &str, _port: u16) -> anyhow::Result<std::net::SocketAddr> {
        anyhow::bail!("no previews here")
    }
    async fn running(&self, _name: &str) -> bool {
        false
    }
    async fn logs_tail(&self, _name: &str, _lines: usize) -> String {
        String::new()
    }
    async fn remove(&self, _name: &str) {}
    async fn release(&self, _name: &str) {}
    async fn remove_leftovers(&self, _kind: code_preview::Kind) {}
    fn reach(&self, url: &str) -> String {
        url.to_string()
    }
}

struct Pooled {
    a: App,
    backend: Arc<FakeRunners>,
    alone: Arc<FakeIsolation>,
    pool: Arc<code_preview::Pool>,
    runner: code_preview::CheckRunner,
}

/// A repo whose checks (`run` = milliseconds) run through a pool of `config` on fake runners.
async fn pooled(checks: &[(&str, &str)], config: code_preview::PoolConfig) -> Pooled {
    let toml: String = checks.iter().map(|(n, ms)| format!("[checks.{n}]\nimage = \"busybox\"\nrun = \"{ms}\"\n")).collect();
    let a = app(false, &toml).await;
    let backend = Arc::new(FakeRunners::default());
    let alone = Arc::new(FakeIsolation::default());
    let pool = code_preview::Pool::new(backend.clone(), config);
    let runner = code_preview::CheckRunner::pooled(alone.clone(), pool.clone());
    Pooled { a, backend, alone, pool, runner }
}

fn config(runner_cpus: u32, node_cpus: u32) -> code_preview::PoolConfig {
    use code_preview::pool::Size;
    code_preview::PoolConfig {
        runner: Size { millicpus: runner_cpus * 1000, memory_mb: 8192 },
        node: Size { millicpus: node_cpus * 1000, memory_mb: 65536 },
        slots: 8,
        runners: 8,
        idle: Duration::from_secs(600),
        keep: Duration::from_secs(3600),
        disk_mb: 20 << 10,
    }
}

impl Pooled {
    fn head(&self) -> code_store::ChangesetId {
        self.a.code.head(&self.a.repo).unwrap().unwrap()
    }

    async fn run(&self, check: &str, change: Option<&Change>) -> Check {
        self.ran(check, change).await.check
    }

    async fn ran(&self, check: &str, change: Option<&Change>) -> code_control::Ran {
        let trusted = change.is_none_or(|c| c.trusted);
        let tree = Tree { code: &self.a.code, repo: &self.a.repo.id, cs: self.head(), stage: code_control::Stage::Change, trusted };
        let k = code_preview::runner::queued(check);
        self.runner.run(&self.a.repo, change, &tree, &k).await.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checks_pack_into_one_warm_runner_within_the_node_bound() {
    // Runners of 2 CPUs on a node of 2: three 1-CPU checks share one runner, two at a time.
    let p = pooled(&[("a", "300"), ("b", "300"), ("c", "300")], config(2, 2)).await;
    let (a, b, c) = tokio::join!(p.run("a", None), p.run("b", None), p.run("c", None));
    for k in [&a, &b, &c] {
        assert_eq!(k.status, CheckStatus::Success, "{:?}", k.summary);
        assert!(k.summary.as_deref().unwrap().contains("2 files synced"), "{:?}", k.summary);
    }
    assert_eq!(p.backend.most.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(p.pool.counts().created, 1);
    assert!(c.summary.as_deref().unwrap().contains(", warm,") || a.summary.as_deref().unwrap().contains(", warm,") || b.summary.as_deref().unwrap().contains(", warm,"), "one found the runner running");
    assert_eq!(*p.alone.runs.lock(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_job_runs_again_alone_and_a_forks_head_never_shares_a_runner() {
    let p = pooled(&[("t", "50")], config(4, 8)).await;
    p.backend.lose.store(true, std::sync::atomic::Ordering::SeqCst);
    let k = p.run("t", None).await;
    let s = k.summary.unwrap();
    assert!(s.starts_with("passed") && s.contains("its runner went away; ran again in a container of its own") && s.contains("alone"), "{s}");
    assert_eq!((p.pool.counts().lost, *p.alone.runs.lock()), (1, 1));
    assert!(p.backend.calls.lock().iter().any(|c| c.starts_with("remove ")), "the lost runner is removed");

    let mut fork = p.a.change(json!({ "x": { "content": "1" } })).await;
    fork.trusted = false;
    let created = p.pool.counts().created;
    let k = p.run("t", Some(&fork)).await;
    assert_eq!(k.status, CheckStatus::Success);
    assert!(!k.summary.unwrap().contains("runner"));
    assert_eq!((p.pool.counts().created, *p.alone.runs.lock()), (created, 2), "a container of its own, no runner");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_dropped_while_its_runner_is_looked_at_frees_its_slot() {
    let p = pooled(&[("t", "10")], config(4, 8)).await;
    p.backend.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    // The merge queue's timeout drops a run while its runner is being looked at after the job.
    assert!(tokio::time::timeout(Duration::from_millis(300), p.run("t", None)).await.is_err());
    p.backend.hold.store(false, std::sync::atomic::Ordering::SeqCst);
    p.backend.held.notify_waiters();
    let k = tokio::time::timeout(Duration::from_secs(10), p.run("t", None)).await.expect("the next run of the check isn't wedged behind it");
    assert_eq!(k.status, CheckStatus::Success, "{:?}", k.summary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_run_whose_stop_isnt_confirmed_loses_its_runner() {
    let p = pooled(&[("t", "5000")], config(4, 8)).await;
    p.backend.unstoppable.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(tokio::time::timeout(Duration::from_millis(300), p.run("t", None)).await.is_err());
    until("the runner to be removed", 10, || p.backend.calls.lock().iter().any(|c| c.starts_with("remove ")).then_some(())).await;
    assert_eq!(p.pool.runners(), (0, 0));
}

/// A check alone (a fork's head) whose container can't be made, as Docker says it: the run's
/// outcome says whose that is.
async fn couldnt_run(docker_says: &str) -> code_control::Ran {
    let p = pooled(&[("t", "10")], config(4, 8)).await;
    *p.alone.fail.lock() = Some(docker_says.to_string());
    let mut fork = p.a.change(json!({ "x": { "content": "1" } })).await;
    fork.trusted = false;
    p.ran("t", Some(&fork)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_the_registry_doesnt_have_is_the_trees_failure() {
    let r = couldnt_run("docker create: Unable to find image 'nope:1' locally\ndocker: Error response from daemon: pull access denied for nope, repository does not exist or may require 'docker login'").await;
    assert_eq!((r.check.status, r.outcome), (CheckStatus::Failure, code_control::RunOutcome::CouldntRun { cause: code_control::Cause::Spec, about: Some(code_control::About::Image) }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_daemon_that_doesnt_answer_is_rolls() {
    let r = couldnt_run("docker create: Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?").await;
    assert_eq!((r.check.status, r.outcome), (CheckStatus::Failure, code_control::RunOutcome::CouldntRun { cause: code_control::Cause::Roll, about: None }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_runners_sleep_and_wake_for_the_next_check() {
    let mut c = config(4, 8);
    c.idle = Duration::from_millis(100);
    let p = pooled(&[("t", "10")], c).await;
    let k = p.run("t", None).await;
    assert!(k.summary.unwrap().contains("new runner"));
    until("the runner to sleep", 10, || p.backend.calls.lock().iter().any(|c| c.starts_with("sleep ")).then_some(())).await;
    assert_eq!(p.pool.runners(), (0, 1));
    let k = p.run("t", None).await;
    assert!(k.summary.unwrap().contains("woke its runner"));
    assert_eq!((p.pool.counts().created, p.pool.counts().woken), (1, 1));
}

/// roll CI: a tree the merge queue tested green lands without its post-merge run running it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tree_the_queue_tested_isnt_run_again_after_landing() {
    let a = app(true, TOML).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    a.queue().await;
    // Two changes in one batch: its tip is a tree neither change's head had, so the queue runs it.
    a.code.set_queue_paused(&a.repo(), &code_control::Caller::Admin, true).unwrap();
    let x = a.change(json!({ "x": { "content": "1" } })).await;
    let y = a.change(json!({ "y": { "content": "1" } })).await;
    until("both changes' checks", 10, || (a.check(&x).is_some() && a.check(&y).is_some()).then_some(())).await;
    a.enqueue(&x).await;
    a.enqueue(&y).await;
    let before = a.runs();
    a.code.set_queue_paused(&a.repo(), &code_control::Caller::Admin, false).unwrap();
    until("the batch to land", 10, || a.landed(&x).and(a.landed(&y))).await;
    let head = code_control::cs_id(&a.code.head(&a.repo).unwrap().unwrap());
    until("the post-merge run of the tip", 10, || (a.last_main_pass().as_deref() == Some(head.as_str())).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(a.runs(), before + 1, "the queue ran the tip once; the post-merge run took its pass");
    assert!(a.code.db.ci_counters(&a.repo.id).unwrap().tested_tree >= 1);
}

/// roll CI: a check whose `paths` didn't change is skipped, says why, and counts for the rule that
/// requires it, so the change lands without a run anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_whose_paths_didnt_change_is_skipped_and_the_change_still_lands() {
    let toml = format!("{TOML}paths = [\"src/**\"]\n[queue]\nrequire_change_checks = true\n");
    let a = app(true, &toml).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    a.queue().await;
    let c = a.change(json!({ "docs/a.md": { "content": "hi" } })).await;
    let k = until("the change's check", 10, || a.check(&c)).await;
    assert_eq!((k.status, decided(&k)), (CheckStatus::Skipped, DecisionKind::Skipped));
    assert!(k.summary.as_deref().unwrap().starts_with("skipped: nothing under src/** changed since its merge base cs_"), "{k:?}");
    a.enqueue(&c).await;
    until("the change to land", 10, || a.landed(&c)).await;
    until("the post-merge decision", 10, || (a.code.db.ci_counters(&a.repo.id).unwrap().skipped == 3).then_some(())).await;
    assert_eq!(a.runs(), 1, "skipped on the change, in the queue and after landing");
}

/// roll CI: the rules are the default branch's. A change that edits roll.toml runs everything, and
/// a change carrying an older roll.toml (one that would skip) gets the default branch's rules.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rules_are_the_default_branchs_and_editing_roll_toml_runs_everything() {
    let scoped = format!("{TOML}paths = [\"src/**\"]\n");
    let a = app(true, &scoped).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    let edits = a.change(json!({ "roll.toml": { "content": format!("{scoped}# tuned\n") } })).await;
    let k = until("the roll.toml change's check", 10, || a.check(&edits)).await;
    assert_eq!((k.status, decided(&k)), (CheckStatus::Success, DecisionKind::Run));
    assert!(k.decision.unwrap().reason.starts_with("runs: roll.toml changed, so every check runs"));

    // main drops `paths`; a change branched before that still has them in its tree.
    let old_main = code_control::cs_id(&a.code.head(&a.repo).unwrap().unwrap());
    a.land(json!({ "roll.toml": { "content": TOML } })).await;
    let input = json!({ "title": "docs", "message": "docs", "base": old_main, "files": { "docs/a.md": { "content": "hi" } } });
    let c = a.code.create_change(&a.repo, &code_control::Caller::Admin, &input, None).await.unwrap();
    let k = until("the old-based change's check", 10, || a.check(&c)).await;
    assert_eq!((k.status, decided(&k)), (CheckStatus::Success, DecisionKind::Run), "main's rule has no paths: it runs");
}

/// roll CI: a pass on the same inputs stands for a run (and says where it came from); a fork's
/// head reads none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passed_result_is_reused_and_an_untrusted_head_gets_none() {
    let a = app(true, &format!("{TOML}paths = [\"src/**\"]\n")).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    let first = a.change(json!({ "src/a": { "content": "1" } })).await;
    until("the first change's check", 10, || a.check(&first)).await;
    let runs = a.runs();
    let same = a.change(json!({ "src/a": { "content": "1" }, "docs/b.md": { "content": "x" } })).await;
    let k = until("the second change's check", 10, || a.check(&same)).await;
    assert_eq!((k.status, decided(&k)), (CheckStatus::Success, DecisionKind::Reused));
    let d = k.decision.unwrap();
    assert_eq!(d.from.as_deref(), Some(a.get(&first.id).head.as_str()));
    assert!(d.reason.starts_with("reused: passed on the same inputs (src/** and its spec)"), "{}", d.reason);
    assert_eq!(a.runs(), runs);

    let input = json!({ "title": "fork", "message": "fork", "files": { "src/a": { "content": "1" }, "n": { "content": "fork" } } });
    let fork = a.code.create_change_as(&a.repo, &code_control::Caller::Admin, &input, None, false).await.unwrap();
    a.code.approve_run(&a.repo, &code_control::Caller::Admin, &fork).unwrap();
    let k = until("the fork's check", 10, || a.check(&fork)).await;
    assert_eq!((k.status, decided(&k)), (CheckStatus::Success, DecisionKind::Run));
    assert_eq!(a.runs(), runs + 1);
}

/// roll CI: with `[ci] select = "auto"`, a check history says won't fail is left to the merge
/// queue, which still tests the tree before it lands: a change that breaks it never lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_opted_in_deferral_still_runs_before_the_tree_lands_on_a_queue_repo() {
    let a = app(true, &format!("{TOML}[ci]\nselect = \"auto\"\n")).await;
    until("the first post-merge run", 10, || a.main_green()).await;
    a.queue().await;
    a.code
        .db
        .update_ci_stats(&a.repo.id, "test", |s| {
            s.runs = 200;
            s.failures = 1;
            s.prefixes.insert("status".into(), [40, 0]);
        })
        .unwrap();
    let c = a.change(json!({ "status": { "content": "fail" } })).await;
    let k = until("the change's check", 10, || a.check(&c)).await;
    assert_eq!((k.status, decided(&k)), (CheckStatus::Skipped, DecisionKind::Deferred));
    let d = k.decision.unwrap();
    assert_eq!(d.stage.as_deref(), Some("queue"));
    assert!(d.reason.starts_with("deferred to the merge queue, which tests it before it lands: it failed 1 of its last 200 runs"), "{}", d.reason);
    assert_eq!(a.runs(), 1, "nothing ran on the change");

    a.enqueue(&c).await;
    until("the queue to eject it", 10, || (a.get(&c.id).queue.as_ref().map(|q| q.state.as_str()) == Some("ejected")).then_some(())).await;
    assert!(a.runs() >= 2, "the queue ran it");
    let head = a.code.head(&a.repo).unwrap().unwrap();
    assert_eq!(&a.code.store.read_file(&a.repo.id, &head, "status").await.unwrap().unwrap().data[..], b"pass", "the change that breaks it never landed");
}

/// roll CI: when roll couldn't run the post-merge checks itself (its runner failed), nothing is
/// blamed: no broken-main item, no revert. It tries again, shows it on the repo, and clears once
/// a run works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_post_merge_run_roll_couldnt_do_reverts_nothing() {
    let a = app(true, &format!("{TOML}[main]\nauto_revert = true\n")).await;
    until("the first post-merge run", 10, || a.main_green()).await;
    a.runner.broken.store(true, std::sync::atomic::Ordering::SeqCst);
    a.land(json!({ "n": { "content": "2" } })).await;
    let t = until("roll's trouble shown", 10, || a.code.ci_trouble(&a.repo.id).into_iter().find(|t| t.scope == "main" && t.state == "stalled")).await;
    assert!(t.said().contains("couldn't run test") && t.why.contains("couldn't pull the image"), "{t:?}");
    assert!(a.broken().is_empty(), "no broken-main item");
    assert!(a.code.db.changes(&a.repo.id, None, 50).unwrap().iter().all(|c| !c.title.starts_with("Revert")), "nothing reverted");
    a.runner.broken.store(false, std::sync::atomic::Ordering::SeqCst);
    until("a run that works", 10, || a.code.ci_trouble(&a.repo.id).is_empty().then_some(())).await;
    until("main green again", 10, || a.main_green()).await;
}

/// roll CI: after a merge, an image gone upstream (the runner says `Spec`, about the image) on a
/// landing that only edited another field of the check's table is roll's: retried and shown,
/// nothing reverted, no broken-main item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vanished_image_after_a_merge_is_rolls() {
    let a = app(true, &format!("{TOML}[main]\nauto_revert = true\n")).await;
    until("the first post-merge run", 10, || a.main_green()).await;
    a.land(json!({ "roll.toml": { "content": format!("{TOML}timeout = 60\n[main]\nauto_revert = true\n") }, "unrunnable": { "content": "image" } })).await;
    let t = until("roll's trouble shown", 10, || a.code.ci_trouble(&a.repo.id).into_iter().find(|t| t.scope == "main")).await;
    assert!(t.why.contains("manifest unknown"), "{t:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(a.broken().is_empty(), "no broken-main item");
    assert!(a.code.db.changes(&a.repo.id, None, 50).unwrap().iter().all(|c| !c.title.starts_with("Revert")), "nothing reverted");
}

/// roll CI: one check roll couldn't run after a merge doesn't hide another's real failure on the
/// same head: the failure is reported, the head is never green, and the other is retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_errored_post_merge_check_hides_no_real_failure() {
    let lint = "[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n";
    let a = app(true, &format!("{TOML}{lint}")).await;
    until("the first post-merge run", 10, || a.main_green()).await;
    a.land(json!({ "status": { "content": "fail" }, "lint-broken": { "content": "x" } })).await;
    let item = until("a broken-main item", 10, || a.broken().into_iter().next()).await;
    assert!(item.body.contains("test"), "{}", item.body);
    let t = until("lint retried", 10, || a.code.ci_trouble(&a.repo.id).into_iter().find(|t| t.scope == "main")).await;
    assert_eq!(t.check, "lint");
    assert!(a.main_green().is_none());
}
