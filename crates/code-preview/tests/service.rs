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

/// Plans one check, `test`, plus `lint` (as below) and as many `wide-<n>` as the tree's `wide` file
/// says (each passing at once; roll.toml declares at most 32, the runner plans what it plans). A
/// `test` run fails when the tree's `status` file says `fail`, sleeps for the
/// milliseconds in `delay`, and records which change it ran for and the tree's `n` (and, in
/// `untrusted`, the `n` of trees it was told aren't the repo's own).
#[derive(Default)]
struct FakeRunner {
    plans: Mutex<usize>,
    runs: Mutex<Vec<(Option<String>, String)>>,
    untrusted: Mutex<Vec<String>>,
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
        let toml = read(tree, "roll.toml").await;
        let mut plan = vec![queued("test")];
        if toml.contains("[checks.lint]") {
            plan.push(queued("lint"));
        }
        let wide = read(tree, "wide").await.parse::<usize>().unwrap_or(0);
        plan.extend((0..wide).map(|i| queued(&format!("wide-{i:03}"))));
        Ok(plan)
    }

    async fn run(&self, _repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check, _log: &code_control::ci::RunLog) -> anyhow::Result<Ran> {
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("couldn't pull the image");
        }
        // `lint` can't be run by roll's runner while the tree has `lint-broken`.
        if check.name == "lint" {
            if !read(tree, "lint-broken").await.is_empty() {
                anyhow::bail!("couldn't pull lint's image");
            }
            if read(tree, "lint-status").await == "fail" {
                return Ok(Check { status: CheckStatus::Failure, summary: Some("lint: 1 problem".into()), ..check.clone() }.into());
            }
            return Ok(Check { status: CheckStatus::Success, summary: Some("ok".into()), ..check.clone() }.into());
        }
        if check.name.starts_with("wide-") {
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
        if !tree.trusted {
            self.untrusted.lock().push(n.clone());
        }
        self.runs.lock().push((change.map(|c| c.id.clone()), n));
        let fail = read(tree, "status").await == "fail" || read(tree, "status2").await == "fail";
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
    app_with(start, toml, |_| {}).await
}

async fn app_with(start: bool, toml: &str, f: impl FnOnce(&mut Config)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let mut config = Config::local(dir.path().to_path_buf());
    // roll's own failures are tried again quickly here.
    config.ci_retry = code_control::ci::Retry { first: Duration::from_millis(50), attempts: 2, probe: Duration::from_millis(200) };
    f(&mut config);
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

    // A slow failing revision, then a quick passing one: the slow run is for a head the change has
    // left, so it's stopped, and says nothing of the new head.
    let slow = json!({ "changeset": null, "message": "slow", "files": { "status": { "content": "fail" }, "delay": { "content": "60000" } } });
    let c2 = a.code.revise_change(&a.repo, &code_control::Caller::Admin, &a.get(&c.id), &slow).await.unwrap();
    until("the slow run to start", 10, || (a.get(&c.id).checks.first().map(|k| k.status) == Some(CheckStatus::Running)).then_some(())).await;
    let old = run_of(&a, &c, "test").await["number"].clone();
    let fast = json!({ "message": "fast", "files": { "status": { "content": "pass" }, "delay": { "content": "0" } } });
    let c3 = a.code.revise_change(&a.repo, &code_control::Caller::Admin, &c2, &fast).await.unwrap();
    assert_eq!(c3.revision, 3);
    until("the fast run", 10, || (a.get(&c.id).checks.first().map(|k| k.status) == Some(CheckStatus::Success)).then_some(())).await;
    let stopped = until("the slow run to stop", 10, || a.code.db.ci_run(&a.repo.id, old.as_i64().unwrap()).unwrap().filter(|r| r.status == "cancelled")).await;
    assert_eq!(stopped.summary.as_deref(), Some("cancelled by a newer push"));
    let checks = a.get(&c.id).checks;
    assert_eq!((checks.len(), checks[0].status), (1, CheckStatus::Success));
}

/// A check that already runs on the same inputs isn't run twice: a push that doesn't touch what it
/// reads, and another change with the same files, wait for the run that's going and take its pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heads_with_the_same_inputs_share_the_run_thats_going() {
    let a = app(true, &format!("{TOML}paths = [\"src/**\"]\n")).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    let files = json!({ "src/a": { "content": "1" }, "delay": { "content": "2000" } });
    let c = a.change(files.clone()).await;
    until("the run to start", 10, || (a.get(&c.id).checks.first().map(|k| k.status) == Some(CheckStatus::Running)).then_some(())).await;
    let again = json!({ "message": "docs", "files": { "src/a": { "content": "1" }, "delay": { "content": "2000" }, "docs/b.md": { "content": "x" } } });
    a.code.revise_change(&a.repo, &code_control::Caller::Admin, &a.get(&c.id), &again).await.unwrap();
    let other = a.change(files).await;
    for c in [&c, &other] {
        let k = until("its check", 20, || a.check(c)).await;
        assert_eq!(k.status, CheckStatus::Success);
        assert!(matches!(decided(&k), DecisionKind::Reused | DecisionKind::TestedTree), "{k:?}");
    }
    assert_eq!(a.runs(), 2, "main's, and one for the three heads");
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

/// `[main] every`: landings on a green main within it share one run, of the newest head.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn landings_within_every_share_one_post_merge_run() {
    let a = app(true, &format!("{TOML}[main]\nevery = 3\n")).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    for n in ["1", "2", "3"] {
        a.land(json!({ "n": { "content": n } })).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(a.main_runs().len(), 1, "its turn hasn't come");
    until("the shared run", 10, || a.main_runs().contains(&"3".to_string()).then_some(())).await;
    assert_eq!(a.main_runs().len(), 2, "{:?}", a.main_runs());
}

/// A second break while the first one's item is open gets its own item and culprit; and a check
/// that still fails once the revert of what broke it landed is a new break too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_break_of_main_gets_its_own_item() {
    let a = app(true, &format!("{TOML}[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n")).await;
    // What bisects.
    a.code.set_runner(a.runner.clone());
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    a.land(json!({ "status": { "content": "fail" } })).await;
    until("the first item", 10, || (a.broken().len() == 1).then_some(())).await;
    a.land(json!({ "lint-status": { "content": "fail" }, "n": { "content": "2" } })).await;
    let titled = |end: &str| a.broken().into_iter().find(|w| w.title.ends_with(end));
    let lint = until("lint's own item", 10, || titled("(lint)")).await;
    assert!(lint.body.contains("Bisected to `cs_") && !lint.body.contains("boom"), "{}", lint.body);

    // Something else breaks `test` too, unseen behind the first; then the first is reverted.
    a.land(json!({ "status2": { "content": "fail" }, "n": { "content": "3" } })).await;
    until("its run", 10, || a.main_runs().contains(&"3".to_string()).then_some(())).await;
    let first = titled("(test)").unwrap();
    let revert = until("the first's revert", 10, || a.code.db.changes(&a.repo.id, None, 50).unwrap().into_iter().find(|c| c.work_item.as_deref() == Some(first.id.as_str()))).await;
    a.code.land_revert(&a.repo, &revert).await.unwrap();
    let again = until("a new item for test", 10, || a.broken().into_iter().find(|w| w.id != first.id && w.title.ends_with("(test)"))).await;
    assert!(again.body.contains("something else broke it too"), "{}", again.body);
}

/// roll CI's verdict on a landed head, which roll apps' `wait_for_ci` deploys on
/// (docs/apps/README.md, "Wait for CI"): pending until its post-merge run decides it, then failed
/// or passed. Asked by the head's git commit, as roll apps asks. A landing whose run a newer one
/// replaced (it landed while a run was going) is covered by the checked head that contains it,
/// which is what then deploys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landed_heads_post_merge_verdict_is_what_a_deploy_waits_on() {
    use code_control::ci::Landed;
    let a = app(true, TOML).await;
    a.code.set_runner(a.runner.clone());
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    let head = |a: &App| {
        let cs = a.code.head(&a.repo).unwrap().unwrap();
        a.code.store.derive_git(&a.repo.id, &cs).unwrap().0.to_string()
    };
    let of = |a: &App, sha: String| {
        let (code, repo) = (a.code.clone(), a.repo.clone());
        async move { code.landed_ci(&repo, &sha).await.unwrap() }
    };
    let verdict = |a: &App| of(a, head(a));
    a.land(json!({ "status": { "content": "fail" }, "delay": { "content": "800" }, "n": { "content": "1" } })).await;
    assert_eq!(verdict(&a).await, Landed::Pending, "its run hasn't decided it yet");
    let deadline = Instant::now() + Duration::from_secs(10);
    while verdict(&a).await == Landed::Pending {
        assert!(Instant::now() < deadline, "the failing run's verdict");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(verdict(&a).await, Landed::Failed("test".into()));
    a.land(json!({ "status": { "content": "pass" }, "delay": { "content": "0" }, "n": { "content": "2" } })).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while verdict(&a).await == Landed::Pending {
        assert!(Instant::now() < deadline, "the passing run's verdict");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(verdict(&a).await, Landed::Passed);

    // Three landings while a run goes: the second replaces the first in the run's queue, so the
    // first never gets a run of its own, and the head checked after it, which contains it,
    // decides it. (Had that head failed, the bisect back to the last green head would run it.)
    let planned = *a.runner.plans.lock();
    a.land(json!({ "delay": { "content": "1500" }, "n": { "content": "3" } })).await;
    until("the slow run to start", 10, || (*a.runner.plans.lock() > planned).then_some(())).await;
    a.land(json!({ "delay": { "content": "0" }, "n": { "content": "4" } })).await;
    let skipped = head(&a);
    a.land(json!({ "n": { "content": "5" } })).await;
    let covering = head(&a);
    let deadline = Instant::now() + Duration::from_secs(10);
    while of(&a, skipped.clone()).await == Landed::Pending {
        assert!(Instant::now() < deadline, "the covering head's verdict");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(of(&a, skipped.clone()).await, Landed::Covered(covering), "the head that ran the checks is what deploys");
    assert!(!a.main_runs().contains(&"4".to_string()), "decided with no run of its own: {:?}", a.main_runs());

    // A covering head is judged by all of its own records, never by the part of them inside the
    // newest 200: the head that failed `test` has that record past the window's edge, under a
    // newer head's 171, and its passing ones inside it. It still holds the landing, and the newer
    // head, once it passes, is what deploys.
    let planned = *a.runner.plans.lock();
    a.land(json!({ "delay": { "content": "1500" }, "n": { "content": "6" } })).await;
    until("the slow run to start", 10, || (*a.runner.plans.lock() > planned).then_some(())).await;
    a.land(json!({ "delay": { "content": "0" }, "n": { "content": "7" } })).await;
    let skipped = head(&a);
    a.land(json!({ "status": { "content": "fail" }, "wide": { "content": "50" }, "n": { "content": "8" } })).await;
    let failed = head(&a);
    let deadline = Instant::now() + Duration::from_secs(10);
    while of(&a, failed.clone()).await == Landed::Pending {
        assert!(Instant::now() < deadline, "the failing head's verdict");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(of(&a, failed).await, Landed::Failed("test".into()));
    assert!(matches!(of(&a, skipped.clone()).await, Landed::Held(_)), "held by the head that failed");
    a.land(json!({ "status": { "content": "pass" }, "wide": { "content": "170" }, "n": { "content": "9" } })).await;
    let covering = head(&a);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match of(&a, skipped.clone()).await {
            Landed::Covered(by) => {
                assert_eq!(by, covering, "the failed head's passing records alone never cover it");
                break;
            }
            other => assert!(Instant::now() < deadline, "the newer head's verdict: {other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
    a.code.close_change(&a.get(&c2.id), None).unwrap();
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
    let untrusted = a.runner.untrusted.lock().clone();
    assert!(!untrusted.is_empty() && untrusted.iter().all(|n| n == "fork"), "only the fork's tree is untrusted: {untrusted:?}");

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

// ── the node bound, with a fake backend (no Docker) ──

/// A backend without layered volumes (every run is cold) whose jobs take the milliseconds their
/// `run` says, counting how many run at once.
#[derive(Default)]
struct Counting {
    running: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl code_preview::pool::Backend for Counting {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn ready(&self) -> anyhow::Result<()> {
        anyhow::bail!("no layered volumes here")
    }
    fn max_lowers(&self) -> usize {
        16
    }
    async fn ensure_image(&self, _image: &str) -> Result<(), code_preview::isolation::Couldnt> {
        Ok(())
    }
    async fn abort(&self, _: &str) {}
    async fn run(&self, _name: &str, job: &code_preview::pool::Job, _fs: code_preview::pool::Fs<'_>, _tail: Arc<Mutex<code_preview::docker::Tail>>) -> code_preview::pool::Finished {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.running.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(now, SeqCst);
        tokio::time::sleep(Duration::from_millis(job.run.parse().unwrap_or(0))).await;
        self.running.fetch_sub(1, SeqCst);
        code_preview::pool::Finished { end: code_preview::pool::End::Exited(0), prepare: Duration::ZERO, run: Duration::ZERO, used: None }
    }
    async fn new_upper(&self, _: &str, _: code_preview::pool::layers::TarIn, _: &[String]) -> anyhow::Result<()> {
        unreachable!("every run is cold")
    }
    async fn list_upper(&self, _: &str) -> anyhow::Result<Vec<code_preview::pool::layers::Listed>> {
        unreachable!()
    }
    async fn list_merged(&self, _: &str, _: &[String]) -> anyhow::Result<Vec<code_preview::pool::layers::Listed>> {
        unreachable!()
    }
    async fn keep_upper(&self, _: &str, _: &str) -> anyhow::Result<()> {
        unreachable!()
    }
    async fn drop_upper(&self, _: &str) {}
    async fn put_layer(&self, _: &str, _: code_preview::pool::layers::TarIn, _: &[String]) -> anyhow::Result<()> {
        unreachable!()
    }
    async fn flatten(&self, _: &[String], _: &str) -> anyhow::Result<()> {
        unreachable!()
    }
    async fn drop_layer(&self, _: &str) {}
    async fn layers(&self) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn remove_leftovers(&self) {}
    async fn upper_usage(&self, _: &str) -> anyhow::Result<code_preview::pool::Usage> {
        unreachable!()
    }
    async fn usage(&self) -> Option<code_preview::pool::Usage> {
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checks_pack_onto_the_node_by_what_they_ask_for() {
    use code_preview::pool::Size;
    // Three checks of 1 CPU and one of 2, on a node of 3 CPUs.
    let toml = "[checks.a]\nimage = \"busybox\"\nrun = \"300\"\n[checks.b]\nimage = \"busybox\"\nrun = \"300\"\n\
                [checks.c]\nimage = \"busybox\"\nrun = \"300\"\n[checks.big]\nimage = \"busybox\"\nrun = \"300\"\ncpus = 2\n";
    let a = app(false, toml).await;
    let backend = Arc::new(Counting::default());
    let config = code_preview::PoolConfig { node: Size { millicpus: 3000, memory_mb: 65536 }, disk_mb: 1 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000, watch: true };
    let pool = code_preview::Pool::new(backend.clone(), config);
    let runner = code_preview::CheckRunner::pooled(Arc::new(code_preview::docker::Docker), pool.clone());
    let cs = a.code.head(&a.repo).unwrap().unwrap();
    let tree = Tree { code: &a.code, repo: &a.repo.id, cs, stage: code_control::Stage::Change, trusted: true };
    let run = |n: &'static str| {
        let (runner, tree, repo) = (&runner, &tree, &a.repo);
        async move { runner.run(repo, None, tree, &code_preview::runner::queued(n), &code_control::ci::RunLog::discard()).await.unwrap().check }
    };
    let started = Instant::now();
    let all = futures::future::join_all(["a", "b", "c", "big"].map(run)).await;
    assert!(all.iter().all(|k| k.status == CheckStatus::Success), "{all:?}");
    use std::sync::atomic::Ordering::SeqCst;
    assert!(backend.most.load(SeqCst) <= 3, "{}", backend.most.load(SeqCst));
    // 5 CPUs of work on 3: two rounds at least.
    assert!(started.elapsed() >= Duration::from_millis(600), "{:?}", started.elapsed());
    assert_eq!(pool.counts().fallback, 4);
}

// ── the check runner on a fake isolation ──

/// Containers that start at once: `prepare` fails with `fail` when set; `attach` prints `before`
/// (or `ran`), waits for `release` with `hold` (and says when it's begun), prints `after`, takes
/// `took` and exits with `exit`. `gap` passes between the pieces of `before`.
#[derive(Default)]
struct FakeIsolation {
    fail: Mutex<Option<fn() -> anyhow::Error>>,
    attached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    hold: std::sync::atomic::AtomicBool,
    before: Mutex<Vec<Vec<u8>>>,
    after: Mutex<Vec<Vec<u8>>>,
    took: Mutex<Duration>,
    /// Between the pieces of `before`.
    gap: Mutex<Duration>,
    exit: std::sync::atomic::AtomicI32,
    /// Jobs started.
    attaches: std::sync::atomic::AtomicUsize,
    /// What each job was given as its environment.
    envs: Mutex<Vec<Vec<(String, String)>>>,
}

#[async_trait]
impl code_preview::Isolation for FakeIsolation {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn can(&self) -> code_preview::Can {
        code_preview::Can::NOTHING
    }
    async fn prepare(&self, job: &code_preview::Job, tree: &Path) -> anyhow::Result<()> {
        assert!(tree.join("roll.toml").exists(), "the tree is checked out to copy");
        self.envs.lock().push(job.env.clone());
        match *self.fail.lock() {
            Some(e) => Err(e()),
            None => Ok(()),
        }
    }
    async fn attach(&self, _name: &str, tail: Arc<Mutex<code_preview::docker::Tail>>) -> anyhow::Result<i32> {
        self.attaches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let before = self.before.lock().clone();
        if before.is_empty() {
            tail.lock().push(b"ran\n");
        }
        let gap = *self.gap.lock();
        for (i, piece) in before.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(gap).await;
            }
            tail.lock().push(piece);
        }
        if self.hold.load(std::sync::atomic::Ordering::SeqCst) {
            self.attached.notify_one();
            self.release.notified().await;
        }
        for piece in self.after.lock().clone() {
            tail.lock().push(&piece);
        }
        let took = *self.took.lock();
        tokio::time::sleep(took).await;
        Ok(self.exit.load(std::sync::atomic::Ordering::SeqCst))
    }
    async fn start(&self, _name: &str, _port: u16) -> anyhow::Result<std::net::SocketAddr> {
        anyhow::bail!("no previews here")
    }
    async fn running(&self, _name: &str) -> bool {
        false
    }
    async fn logs_tail(&self, _name: &str, _lines: usize) -> String {
        "what the app printed".into()
    }
    async fn remove(&self, _name: &str) {}
    async fn release(&self, _name: &str) {}
    async fn remove_leftovers(&self, _kind: code_preview::Kind) {}
    fn reach(&self, url: &str) -> String {
        url.to_string()
    }
}

/// roll secrets answering every environment with `answer`.
struct FakeSecrets(fn() -> anyhow::Result<Vec<(String, String)>>);

#[async_trait]
impl code_control::SecretEnv for FakeSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        (self.0)()
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
}

/// Check `t` of acme/web's head (its `roll.toml` is `toml`) through the real runner on `iso`.
async fn run_on(iso: Arc<FakeIsolation>, secrets: Option<FakeSecrets>, toml: &str) -> Ran {
    let a = app(false, toml).await;
    let mut runner = code_preview::CheckRunner::new(iso, 2);
    if let Some(s) = secrets {
        runner = runner.with_secrets(Arc::new(s));
    }
    let cs = a.code.head(&a.repo).unwrap().unwrap();
    let tree = Tree { code: &a.code, repo: &a.repo.id, cs, stage: code_control::Stage::Change, trusted: true };
    runner.run(&a.repo, None, &tree, &code_preview::runner::queued("test"), &code_control::ci::RunLog::discard()).await.unwrap()
}

fn couldnt(r: &Ran) -> (code_control::Cause, Option<code_control::About>) {
    match r.outcome {
        code_control::RunOutcome::CouldntRun { cause, about } => {
            assert_eq!(r.check.status, CheckStatus::Failure);
            (cause, about)
        }
        code_control::RunOutcome::Ran => panic!("it ran: {:?}", r.check.summary),
    }
}

// ── a check on the change's preview (docs/previews.md, "Your own tests on the preview") ──

const E2E_TOML: &str = "[checks.test]\nimage = \"busybox\"\nrun = \"true\"\npreview = true\ntimeout = 30\n";
const PREVIEW_KEY: &str = "rpb_c9_0123456789abcdef0123456789abcdef_feed";

/// roll previews' keys: one for every preview asked for, and which were asked for and ended.
#[derive(Default)]
struct FakeKeys {
    minted: Mutex<Vec<String>>,
    ended: Mutex<Vec<String>>,
}

impl code_control::PreviewKeys for FakeKeys {
    fn mint(&self, preview: &str, _ttl: Duration) -> anyhow::Result<Option<String>> {
        self.minted.lock().push(preview.to_string());
        Ok(Some(PREVIEW_KEY.to_string()))
    }
    fn end(&self, key: &str) {
        self.ended.lock().push(key.to_string());
    }
}

/// What roll previews reports on a change: its preview environment `state` at `head`.
fn preview_at(a: &App, c: &Change, state: &str, head: &str, error: Option<&str>) {
    let service = |name: &str| json!({ "name": name, "url": format!("https://{name}-pr1.preview.test"), "state": "running" });
    let env = json!({ "id": "pv_1", "slug": "pr1", "state": state, "head": head.trim_start_matches("cs_"), "services": [service("web"), service("admin-api")], "resources": [], "sleeping_usd_month": 0.0, "active_usd_hour": 0.0 });
    let p = Preview { state: PreviewState::Creating, url: None, postgres: None, redis: None, error: error.map(str::to_string), created_at: 1, environment: Some(serde_json::from_value(env).unwrap()) };
    a.code.db.set_change_preview(&c.id, Some(&p)).unwrap();
}

/// Check `test` of `c`'s head through `runner`, its tree the repo's own or not (`trusted`).
fn run_for(a: &App, runner: &Arc<code_preview::CheckRunner>, c: &Change, trusted: bool) -> tokio::task::JoinHandle<Ran> {
    let (runner, code, repo, c) = (runner.clone(), a.code.clone(), a.repo.clone(), c.clone());
    tokio::spawn(async move {
        let cs = code.store.resolve(&repo.id, &c.head).unwrap().unwrap();
        let tree = Tree { code: &code, repo: &repo.id, cs, stage: code_control::Stage::Change, trusted };
        runner.run(&repo, Some(&c), &tree, &code_preview::runner::queued("test"), &code_control::ci::RunLog::discard()).await.unwrap()
    })
}

/// A check that says `preview = true` starts nothing while its change's preview isn't ready at
/// the change's head (ready at the head before isn't). Then it runs with the preview's address,
/// each service's, and a key for that one run, which ends with it and never shows in its output.
/// A preview that failed at the head fails the check, saying why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_on_the_preview_waits_for_it_and_gets_its_url_and_key() {
    use std::sync::atomic::Ordering::SeqCst;
    let a = app(false, E2E_TOML).await;
    let c = a.change(json!({ "x": { "content": "1" } })).await;
    let iso = Arc::new(FakeIsolation::default());
    *iso.before.lock() = vec![format!("GET / with {PREVIEW_KEY}\n").into_bytes()];
    let keys = Arc::new(FakeKeys::default());
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2).with_preview_keys(keys.clone()));
    preview_at(&a, &c, "ready", "cs_an-earlier-head", None);
    let run = run_for(&a, &runner, &c, true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!((iso.attaches.load(SeqCst), keys.minted.lock().len()), (0, 0), "it started, or took a key, before its preview was ready at this head");
    preview_at(&a, &c, "ready", &c.head, None);
    let ran = run.await.unwrap();
    let summary = ran.check.summary.clone().unwrap_or_default();
    assert_eq!(ran.check.status, CheckStatus::Success, "{summary}");
    let env = iso.envs.lock().last().cloned().unwrap();
    let var = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(var("ROLL_PREVIEW_URL"), Some("https://web-pr1.preview.test"), "the first service's");
    assert_eq!(var("ROLL_PREVIEW_URL_ADMIN_API"), Some("https://admin-api-pr1.preview.test"), "each service's by name");
    assert_eq!(var("ROLL_PREVIEW_BYPASS"), Some(PREVIEW_KEY));
    assert_eq!((keys.minted.lock().clone(), keys.ended.lock().clone()), (vec!["pv_1".to_string()], vec![PREVIEW_KEY.to_string()]), "one key, for its preview, ended with the run");
    assert!(summary.contains("on its preview") && !summary.contains(PREVIEW_KEY), "the key is masked in what it printed: {summary}");

    preview_at(&a, &c, "failed", &c.head, Some("web: the build exited 1\nmore"));
    let ran = run_for(&a, &runner, &c, true).await.unwrap();
    let summary = ran.check.summary.clone().unwrap_or_default();
    assert_eq!(ran.check.status, CheckStatus::Failure);
    assert!(summary.contains("its preview failed at this head") && !summary.contains("the build exited 1") && iso.attaches.load(SeqCst) == 1, "{summary}");
}

/// Code from outside the repo never gets the preview's key: a fork's head (approved to run) runs
/// its check with the preview's address alone, and roll previews isn't asked for a key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forks_check_on_the_preview_gets_no_key() {
    let a = app(false, E2E_TOML).await;
    let input = json!({ "title": "from a fork", "message": "fork", "files": { "x": { "content": "1" } } });
    let fork = a.code.create_change_as(&a.repo, &code_control::Caller::Admin, &input, None, false).await.unwrap();
    assert!(!fork.trusted);
    let iso = Arc::new(FakeIsolation::default());
    let keys = Arc::new(FakeKeys::default());
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2).with_preview_keys(keys.clone()));
    preview_at(&a, &fork, "ready", &fork.head, None);
    let ran = run_for(&a, &runner, &fork, false).await.unwrap();
    let summary = ran.check.summary.clone().unwrap_or_default();
    assert_eq!(ran.check.status, CheckStatus::Success, "{summary}");
    let env = iso.envs.lock().last().cloned().unwrap();
    assert!(env.iter().any(|(k, v)| k == "ROLL_PREVIEW_URL" && v == "https://web-pr1.preview.test"), "{env:?}");
    assert!(env.iter().all(|(k, v)| k != "ROLL_PREVIEW_BYPASS" && v != PREVIEW_KEY), "a fork's job got the key: {env:?}");
    assert!(keys.minted.lock().is_empty(), "a key was made for a fork's run");
    assert!(summary.contains("without a key"), "{summary}");
}

const SECRETS_TOML: &str = "[checks.test]\nimage = \"busybox\"\nrun = \"true\"\nsecrets = \"staging\"\n";

/// A check's work tree is leased only while it's copied in: while the check runs, every one of
/// the repo's work trees is free for other jobs (no throwaway checkout).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_check_holds_no_work_tree() {
    let a = app(false, TOML).await;
    let iso = Arc::new(FakeIsolation::default());
    iso.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let runner = code_preview::CheckRunner::new(iso.clone(), 2);
    let cs = a.code.head(&a.repo).unwrap().unwrap();
    let (code, repo) = (a.code.clone(), a.repo.clone());
    let run = tokio::spawn(async move {
        let tree = Tree { code: &code, repo: &repo.id, cs, stage: code_control::Stage::Change, trusted: true };
        runner.run(&repo, None, &tree, &code_preview::runner::queued("test"), &code_control::ci::RunLog::discard()).await.unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), iso.attached.notified()).await.expect("the check to start");
    let mut held = Vec::new();
    for _ in 0..code_control::checkout::TREES_PER_REPO {
        held.push(a.code.checkout(&a.repo.id, &cs).await.unwrap());
    }
    assert_eq!(a.code.checkout_counts().2, 0, "a work tree was still leased by the running check");
    drop(held);
    iso.release.notify_one();
    let ran = run.await.unwrap();
    assert_eq!((ran.check.status, ran.outcome), (CheckStatus::Success, code_control::RunOutcome::Ran));
    assert!(ran.timings.is_some_and(|t| t.first_output.is_some()));
}

/// An image the registry refuses is the table's; the isolation says so, typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_the_registry_refuses_is_the_tables() {
    let iso = Arc::new(FakeIsolation::default());
    *iso.fail.lock() = Some(|| code_preview::isolation::Couldnt::spec(code_control::About::Image, "pulling nope:1: pull access denied for nope".into()).into());
    let r = run_on(iso, None, TOML).await;
    assert_eq!(couldnt(&r), (code_control::Cause::Spec, Some(code_control::About::Image)));
    assert!(r.check.summary.unwrap().starts_with("this check can't run: pulling nope:1"));
}

/// Docker not answering is roll's, whatever it says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_daemon_that_doesnt_answer_is_rolls() {
    let iso = Arc::new(FakeIsolation::default());
    *iso.fail.lock() = Some(|| anyhow::anyhow!("docker info: Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"));
    let r = run_on(iso, None, TOML).await;
    assert_eq!(couldnt(&r), (code_control::Cause::Roll, None));
    assert!(r.check.summary.unwrap().starts_with("roll couldn't run this check: "));
}

/// roll secrets refusing the environment (missing, protected, not the repo's) is the table's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_refused_are_the_tables() {
    let refused = FakeSecrets(|| Err(code_control::Refused("staging is protected: protected environments never go to checks or sandboxes".into()).into()));
    let r = run_on(Arc::new(FakeIsolation::default()), Some(refused), SECRETS_TOML).await;
    assert_eq!(couldnt(&r), (code_control::Cause::Spec, Some(code_control::About::Secrets)));
}

/// roll secrets starting, erroring or not on this server is roll's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_unavailable_are_rolls() {
    let starting = FakeSecrets(|| Err(anyhow::anyhow!("roll secrets is starting")));
    let r = run_on(Arc::new(FakeIsolation::default()), Some(starting), SECRETS_TOML).await;
    assert_eq!(couldnt(&r), (code_control::Cause::Roll, None));
    let r = run_on(Arc::new(FakeIsolation::default()), None, SECRETS_TOML).await;
    assert_eq!(couldnt(&r), (code_control::Cause::Roll, None));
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

/// A burst of pushes (`CI_LOAD_N`; 200 with `pnpm test:code --stress`, a minute of a very busy
/// repo), 85 checks each: every head gets every check, and what's told about them stays a few
/// tellings a push however many checks it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_of_pushes_gets_every_check_with_few_tellings() {
    let n: usize = std::env::var("CI_LOAD_N").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let a = app(true, TOML).await;
    until("the first post-merge run", 10, || (a.main_runs().len() == 1).then_some(())).await;
    let told = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (mut events, count) = (a.code.subscribe(), told.clone());
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(e) if e.kind == "change" => drop(count.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
    let t0 = Instant::now();
    let mut pushed = Vec::new();
    for i in 0..n {
        pushed.push(a.change(json!({ "wide": { "content": "84" }, "x": { "content": i.to_string() } })).await);
    }
    let created = t0.elapsed();
    for c in &pushed {
        until("every check of a push", 120, || {
            let checks = a.get(&c.id).checks;
            (checks.len() == 85 && checks.iter().all(|k| k.status == CheckStatus::Success)).then_some(())
        })
        .await;
    }
    let took = t0.elapsed();
    let told = told.load(std::sync::atomic::Ordering::Relaxed);
    println!("ci: {n} pushes with 85 checks each made in {created:.1?}, checked in {took:.1?}: {:.0} checks/s, told {told} times", (n * 85) as f64 / took.as_secs_f64());
    // Each check is queued, starts and ends: one telling each would be 255 a push.
    assert!(told <= n * 30, "{told} tellings of {n} pushes");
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

/// roll secrets that count how often they're read.
#[derive(Default)]
struct CountingSecrets(std::sync::atomic::AtomicUsize);

#[async_trait]
impl code_control::SecretEnv for CountingSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(vec![("TOKEN".into(), "s3cr3t-value".into())])
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
}

/// A check's secrets are read only once it has room to run: a size the node never has refuses
/// it without reading any, and a check waiting behind another holds none while it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_are_read_only_for_a_run_about_to_start() {
    use code_preview::pool::Size;
    use std::sync::atomic::Ordering::SeqCst;
    let toml = "[checks.hog]\nimage = \"busybox\"\nrun = \"800\"\ncpus = 2\n\
                [checks.waits]\nimage = \"busybox\"\nrun = \"10\"\nsecrets = \"staging\"\n\
                [checks.huge]\nimage = \"busybox\"\nrun = \"10\"\nsecrets = \"staging\"\ncpus = 4\n";
    let a = app(false, toml).await;
    let backend = Arc::new(Counting::default());
    let config = code_preview::PoolConfig { node: Size { millicpus: 2000, memory_mb: 65536 }, disk_mb: 1 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000, watch: true };
    let pool = code_preview::Pool::new(backend.clone(), config);
    let secrets = Arc::new(CountingSecrets::default());
    let runner = Arc::new(code_preview::CheckRunner::pooled(Arc::new(code_preview::docker::Docker), pool).with_secrets(secrets.clone()));
    let cs = a.code.head(&a.repo).unwrap().unwrap();
    let run = |n: &'static str| {
        let (runner, code, repo) = (runner.clone(), a.code.clone(), a.repo.clone());
        tokio::spawn(async move {
            let tree = Tree { code: &code, repo: &repo.id, cs, stage: code_control::Stage::Change, trusted: true };
            runner.run(&repo, None, &tree, &code_preview::runner::queued(n), &code_control::ci::RunLog::discard()).await.unwrap()
        })
    };
    // Past the node: refused for its size, no secret read.
    let huge = run("huge").await.unwrap();
    assert_eq!(huge.outcome, code_control::RunOutcome::CouldntRun { cause: code_control::Cause::Spec, about: Some(code_control::About::Size) });
    assert_eq!(secrets.0.load(SeqCst), 0);
    // Behind a check holding the whole node: nothing read while it waits, read once it runs.
    let hog = run("hog");
    until("the hog to run", 10, || (backend.running.load(SeqCst) == 1).then_some(())).await;
    let waits = run("waits");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(secrets.0.load(SeqCst), 0, "a check waiting for room read its secrets");
    let (hog, waits) = (hog.await.unwrap(), waits.await.unwrap());
    assert_eq!((hog.check.status, waits.check.status), (CheckStatus::Success, CheckStatus::Success), "{:?}", waits.check.summary);
    assert_eq!(secrets.0.load(SeqCst), 1);
}

// ── runs as records: logs, cancel, rerun, metering (docs/code/ci-runs.md) ──

/// The API's answer to `method path` (open mode: no token).
async fn api(code: &Arc<Code>, method: &str, path: &str) -> (u16, Value) {
    use tower::ServiceExt;
    let req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(axum::body::Body::from(if method == "POST" { "{}" } else { "" })).unwrap();
    let res = code_control::api::router(code.clone()).oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 64 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Check `change`'s head through `runner` as the checks service does (no post-merge runs).
fn check_change(a: &App, runner: Arc<dyn Runner>, c: &Change) -> tokio::task::JoinHandle<Vec<Check>> {
    let (code, repo, c) = (a.code.clone(), a.repo.clone(), a.get(&c.id));
    tokio::spawn(async move {
        let settings = code.settings(&repo).await;
        let cs = code.store.resolve(&repo.id, &c.head).unwrap().unwrap();
        let numbers = [c.number];
        let job = code_control::ci::Job { repo: &repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: &numbers, rerun: None, look: false };
        let head = c.head.clone();
        let report = |k: &Check| {
            let _ = code.put_check(&code.change_or_404(&c.id).unwrap(), Some(&head), k);
        };
        code.ci_check(&job, &*runner, &|| true, &report).await.unwrap()
    })
}

/// The change's newest run of `check`.
async fn run_of(a: &App, c: &Change, check: &str) -> Value {
    let (_, v) = api(&a.code, "GET", &format!("/v1/code/changes/{}/runs", c.id)).await;
    v["runs"].as_array().unwrap().iter().find(|r| r["check"] == check).cloned().unwrap_or(Value::Null)
}

async fn until_run(a: &App, c: &Change, check: &str, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = run_of(a, c, check).await;
        if ok(&r) {
            return r;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {r}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A failed check's whole output is kept, every piece of it masked, a secret split across two
/// writes and across the log's first two objects included; a reader that starts following while
/// it runs gets what's there, the rest as it comes, and the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_checks_whole_log_is_kept_masked_and_followed_to_its_end() {
    const SECRET: &str = "s3cr3t-token-value-0123";
    let a = app(false, SECRETS_TOML).await;
    let iso = Arc::new(FakeIsolation::default());
    let chunk = code_control::ci::logs::CHUNK as usize;
    let mut head = b"x".repeat(chunk - 10);
    head.extend_from_slice(&SECRET.as_bytes()[..5]);
    *iso.before.lock() = vec![head.clone(), format!("{}\nmore\n", &SECRET[5..]).into_bytes()];
    *iso.after.lock() = vec![b"FAILED: 1 test\n".to_vec()];
    // Longer than the log's writer waits: the first half is written out before the second comes.
    *iso.gap.lock() = Duration::from_millis(1300);
    iso.exit.store(3, std::sync::atomic::Ordering::SeqCst);
    iso.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2).with_secrets(Arc::new(FakeSecrets(|| Ok(vec![("TOKEN".into(), SECRET.into())])))));
    let c = a.change(json!({ "src/x": { "content": "1" } })).await;
    let checking = check_change(&a, runner, &c);
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("the check to start");
    let run = until_run(&a, &c, "test", "the first chunk in object storage", |r| r["log"]["bytes"].as_u64().unwrap_or(0) > 0).await;
    let number = run["number"].as_i64().unwrap();
    assert_eq!((run["status"].as_str(), run["log"]["live"].as_bool()), (Some("running"), Some(true)), "{run}");
    // Follow it from the start while it runs.
    let path = format!("/v1/code/repos/acme/web/ci/runs/{number}/log/stream?offset=0");
    let req = axum::http::Request::builder().uri(&path).body(axum::body::Body::empty()).unwrap();
    let res = tower::ServiceExt::oneshot(code_control::api::router(a.code.clone()), req).await.unwrap();
    assert_eq!(res.status(), 200);
    let follower = tokio::spawn(async move {
        use futures::StreamExt;
        let (mut text, mut buf, mut end) = (String::new(), String::new(), Value::Null);
        let mut body = res.into_body().into_data_stream();
        while let Some(chunk) = body.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
            while let Some(i) = buf.find("\n\n") {
                let ev: String = buf.drain(..i + 2).collect();
                let kind = ev.lines().find_map(|l| l.strip_prefix("event: ")).unwrap_or("").to_string();
                let data: Value = ev.lines().find_map(|l| l.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).unwrap_or(Value::Null);
                match kind.as_str() {
                    "log" => text.push_str(data["text"].as_str().unwrap()),
                    "end" => end = data,
                    _ => {}
                }
            }
            if !end.is_null() {
                break;
            }
        }
        (text, end)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    iso.release.notify_one();
    let checks = tokio::time::timeout(Duration::from_secs(20), checking).await.unwrap().unwrap();
    assert_eq!(checks[0].status, CheckStatus::Failure);
    let (followed, end) = tokio::time::timeout(Duration::from_secs(20), follower).await.unwrap().unwrap();
    let mut want = String::from_utf8(b"x".repeat(chunk - 10)).unwrap();
    want.push_str("***\nmore\nFAILED: 1 test\n");
    assert!(!followed.contains("s3cr3t") && !followed.contains("token-value"), "the secret reached a follower");
    assert_eq!(followed.len(), want.len());
    assert!(followed == want, "the follower got the whole log, masked");
    assert_eq!((end["status"].as_str(), end["outcome"].as_str(), end["size"].as_u64()), (Some("failure"), Some("failed"), Some(want.len() as u64)), "{end}");
    // Read again whole, a piece at a time, after it ended.
    let (mut read, mut offset) = (String::new(), 0);
    loop {
        let (s, v) = api(&a.code, "GET", &format!("/v1/code/repos/acme/web/ci/runs/{number}/log?offset={offset}&limit=100000")).await;
        assert_eq!(s, 200, "{v}");
        read.push_str(v["text"].as_str().unwrap());
        offset = v["next"].as_u64().unwrap();
        if offset >= v["size"].as_u64().unwrap() {
            assert_eq!((v["done"].as_bool(), v["cut"].as_bool()), (Some(true), Some(false)));
            break;
        }
    }
    assert!(read == want, "the log read back whole");
    let (_, run) = api(&a.code, "GET", &format!("/v1/code/repos/acme/web/ci/runs/{number}")).await;
    assert_eq!((run["outcome"]["kind"].as_str(), run["outcome"]["exit_code"].as_i64()), (Some("failed"), Some(3)), "{run}");
    assert!(!run["summary"].as_str().unwrap().contains("s3cr3t"), "the summary is masked as the log is");
    assert_eq!(run["cost"]["charged_to"], "none", "no runner rates here: {run}");
    // The change's check points at its run.
    assert_eq!(a.check(&c).unwrap().decision.unwrap().run, Some(number as u64));
}

/// A person cancels a change's running check: its record says who, its room on the node is given
/// back, and running it again runs it (on that freed room) to an end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_a_run_and_frees_its_room_and_rerun_runs_it() {
    let a = app(false, TOML).await;
    let iso = Arc::new(FakeIsolation::default());
    iso.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    // One run at a time on this node.
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 1).with_rates(rates()));
    a.code.set_runner(runner.clone());
    let c = a.change(json!({ "src/x": { "content": "1" } })).await;
    let checking = check_change(&a, runner, &c);
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("the check to start");
    let run = until_run(&a, &c, "test", "the run to start", |r| r["status"] == "running").await;
    let number = run["number"].as_i64().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (s, v) = api(&a.code, "POST", &format!("/v1/code/repos/acme/web/ci/runs/{number}/cancel")).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!((v["status"].as_str(), v["outcome"]["kind"].as_str()), (Some("cancelled"), Some("cancelled")), "{v}");
    assert!(v["outcome"]["stopped_by"].is_string(), "{v}");
    // The time its job had is charged: a cancel doesn't make it free.
    assert_eq!(v["cost"]["charged_to"], "owner", "{v}");
    assert!(v["cost"]["billed_ms"].as_i64().unwrap() >= 300 && v["cost"]["price_nanos"].as_i64().unwrap() > 0, "{v}");
    let checks = tokio::time::timeout(Duration::from_secs(20), checking).await.unwrap().unwrap();
    assert_eq!(checks[0].status, CheckStatus::Cancelled);
    let (s, _) = api(&a.code, "POST", &format!("/v1/code/repos/acme/web/ci/runs/{number}/cancel")).await;
    assert_eq!(s, 409, "an ended run isn't cancelled again");
    // Run it again: the one slot is free, so it runs, and the change's check passes.
    iso.hold.store(false, std::sync::atomic::Ordering::SeqCst);
    let (s, again) = api(&a.code, "POST", &format!("/v1/code/repos/acme/web/ci/runs/{number}/rerun")).await;
    assert_eq!(s, 202, "{again}");
    let n2 = again["number"].as_i64().unwrap();
    assert!(n2 > number && again["decision"]["kind"] == "run" && again["decision"]["rerun_by"].is_string(), "{again}");
    until_run(&a, &c, "test", "the rerun to pass", |r| r["number"] == n2 && r["status"] == "success").await;
    until("the change's check to pass", 10, || a.check(&c).filter(|k| k.status == CheckStatus::Success)).await;
}

/// A run is charged roll's price for its size and time, by the millisecond: a run of a few hundred
/// milliseconds costs something. What it costs roll is said nowhere. A check decided without
/// running, one roll couldn't run, and one on a node with no rates cost the owner nothing; the
/// usage adds up to the runs and says why each free one was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_is_priced_by_size_and_time_and_what_didnt_run_is_free() {
    let toml = format!("{TOML}[checks.docs]\nimage = \"busybox\"\nrun = \"true\"\npaths = [\"docs/**\"]\n");
    let a = app(false, &toml).await;
    // `docs/**` names something on main, so a change that doesn't touch it skips `docs`.
    a.land(json!({ "docs/readme": { "content": "d" } })).await;
    let iso = Arc::new(FakeIsolation::default());
    *iso.took.lock() = Duration::from_millis(300);
    // AWS Fargate's x86 on-demand rates in us-east-1, written as an operator would.
    let rates = code_control::agents::sandbox::ResourceRates::parse("vcpu=0.04048,memory_gb=0.004445").unwrap();
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2).with_rates(code_preview::RunnerRates { rates, fargate: false }));
    let c1 = a.change(json!({ "src/x": { "content": "1" } })).await;
    check_change(&a, runner.clone(), &c1).await.unwrap();
    // roll's runner fails the next one.
    *iso.fail.lock() = Some(|| anyhow::anyhow!("the daemon went away"));
    let c2 = a.change(json!({ "src/y": { "content": "2" } })).await;
    check_change(&a, runner, &c2).await.unwrap();
    // A node with no rates set: its runs are free, and say so.
    *iso.fail.lock() = None;
    let c3 = a.change(json!({ "src/z": { "content": "3" } })).await;
    check_change(&a, Arc::new(code_preview::CheckRunner::new(iso.clone(), 2)), &c3).await.unwrap();
    let ran = run_of(&a, &c1, "test").await;
    let cost = &ran["cost"];
    assert_eq!(cost["charged_to"], "owner", "{ran}");
    let (p, ms) = (cost["price_nanos"].as_i64().unwrap(), cost["billed_ms"].as_i64().unwrap());
    let (cpus, mb) = (ran["size"]["cpus"].as_f64().unwrap(), ran["size"]["memory_mb"].as_u64().unwrap());
    assert!(ms >= 300 && p == roll_billing::ci::price(roll_billing::ci::billed_millicpus(cpus, mb), ms) as i64, "{ran}");
    assert!(cost.get("cost_nanos").is_none() && cost.get("markup_nanos").is_none(), "{cost}");
    for (k, ch, to, why) in [("docs", &c1, "none", "not_run"), ("docs", &c2, "none", "not_run"), ("test", &c2, "roll", "roll"), ("test", &c3, "none", "no_rates")] {
        let r = run_of(&a, ch, k).await;
        assert_eq!((r["cost"]["charged_to"].as_str(), r["cost"]["price_nanos"].as_i64(), r["cost"]["free_kind"].as_str()), (Some(to), Some(0), Some(why)), "{r}");
    }
    let (s, u) = api(&a.code, "GET", "/v1/code/owners/acme/ci/usage").await;
    assert_eq!(s, 200, "{u}");
    let t = &u["totals"];
    assert_eq!((t["runs"].as_i64(), t["not_run"].as_i64(), t["free_runs"].as_i64()), (Some(1), Some(3), Some(2)), "{u}");
    assert_eq!(t["free"], json!({ "no_rates": 1, "roll": 1, "probe": 0, "audit": 0, "unrunnable": 0, "stopped": 0, "own_runner": 0, "unrecorded": 0 }), "{u}");
    assert_eq!((t["price_nanos"].as_i64(), t["billed_ms"].as_i64()), (Some(p), Some(ms)), "{u}");
    assert!(t.get("roll_cost_nanos").is_none() && u["plan"].is_null(), "nobody is billed here: {u}");
    let (_, r) = api(&a.code, "GET", "/v1/code/repos/acme/web/ci/usage").await;
    assert_eq!(r["totals"], u["totals"], "one repo: the repo's usage is the owner's");
    let (_, v) = api(&a.code, "GET", "/v1/code/repos/acme/web/ci").await;
    assert!(v["counters"]["saved_nanos"].is_i64(), "what it skipped, at what its runs cost: {}", v["counters"]);
}

/// A repo with no `[checks.*]` is offered its own tests as the `roll.toml` they'd make, one the
/// runner takes, beside what its `roll.toml` already says; once it lands there's nothing to offer.
#[tokio::test]
async fn a_repo_with_no_checks_is_offered_its_own_tests() {
    let a = app(false, "[queue]\nbatch_size = 4\n").await;
    a.code.set_runner(Arc::new(code_preview::CheckRunner::new(Arc::new(FakeIsolation::default()), 2)));
    let pkg = json!({ "scripts": { "test": "vitest run", "lint": "eslint ." } }).to_string();
    let ci = "on: pull_request\njobs: { db: { runs-on: ubuntu-latest, services: { pg: { image: postgres } }, steps: [{ run: make test }] } }\n";
    a.land(json!({ "package.json": { "content": pkg }, "package-lock.json": { "content": "{}" }, ".github/workflows/ci.yml": { "content": ci } })).await;
    let (s, v) = api(&a.code, "GET", "/v1/code/repos/acme/web/ci/starter").await;
    assert_eq!((s, v["declares"].as_bool()), (200, Some(false)), "{v}");
    assert_eq!(v["checks"][0], json!({ "name": "test", "image": "node:22", "setup": "npm ci", "run": "npm run test", "from": "package.json" }));
    assert_eq!((v["checks"].as_array().unwrap().len(), v["left_out"][0]["what"].as_str()), (2, Some(".github/workflows/ci.yml: db")), "{v}");
    let text = v["files"]["roll.toml"]["content"].as_str().unwrap();
    assert!(text.starts_with("[queue]\nbatch_size = 4\n"), "{text}");
    let parsed = code_preview::RollToml::parse(text).unwrap();
    assert_eq!(parsed.checks.keys().collect::<Vec<_>>(), ["lint", "test"]);
    a.land(v["files"].clone()).await;
    let (_, v) = api(&a.code, "GET", "/v1/code/repos/acme/web/ci/starter").await;
    assert_eq!((v["declares"].as_bool(), v["files"].is_null()), (Some(true), true), "{v}");
}

/// AWS Fargate's x86 on-demand rates in us-east-1, as an operator would state them.
fn rates() -> code_preview::RunnerRates {
    code_preview::RunnerRates { rates: code_control::agents::sandbox::ResourceRates::parse("vcpu=0.04048,memory_gb=0.004445").unwrap(), fargate: false }
}

/// roll stops waiting for a run (the merge queue's timeout drops it): the time its job had is
/// charged and its record says roll stopped it. A run roll lost (its process went away) is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_run_is_charged_its_time_and_a_lost_one_is_free() {
    let a = app(false, TOML).await;
    let iso = Arc::new(FakeIsolation::default());
    iso.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 1).with_rates(rates()));
    let c = a.change(json!({ "src/x": { "content": "1" } })).await;
    let checking = check_change(&a, runner, &c);
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("the check to start");
    tokio::time::sleep(Duration::from_millis(300)).await;
    checking.abort();
    let r = until_run(&a, &c, "test", "the dropped run's record", |r| r["status"] == "cancelled").await;
    assert_eq!((r["outcome"]["stopped_by"].as_str(), r["cost"]["charged_to"].as_str()), (Some("roll"), Some("owner")), "{r}");
    assert!(r["cost"]["billed_ms"].as_i64().unwrap() >= 300 && r["cost"]["price_nanos"].as_i64().unwrap() > 0, "{r}");
    // A record another process left running (a restart): lost, and free.
    let n = r["number"].as_i64().unwrap();
    a.code.db.sql().execute("UPDATE ci_runs SET status = 'running', process = 'gone', charged_to = NULL, price_nanos = NULL WHERE repo_id = ? AND number = ?", code_sql::params![a.repo.id, n]).unwrap();
    a.code.ci_runs_lost(Some(&a.repo.id)).await;
    let (_, lost) = api(&a.code, "GET", &format!("/v1/code/repos/acme/web/ci/runs/{n}")).await;
    assert_eq!((lost["outcome"]["kind"].as_str(), lost["cost"]["charged_to"].as_str(), lost["cost"]["price_nanos"].as_i64()), (Some("lost"), Some("none"), Some(0)), "{lost}");
}

/// A check the merge queue runs on a change's head for it (owed: a change-stage run with no
/// change of its own) stops with the queue, never by a writer's cancel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_the_queue_owes_isnt_a_writers_to_cancel() {
    let a = app(false, TOML).await;
    let iso = Arc::new(FakeIsolation::default());
    iso.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let runner: Arc<dyn Runner> = Arc::new(code_preview::CheckRunner::new(iso.clone(), 1));
    let c = a.get(&a.change(json!({ "src/x": { "content": "1" } })).await.id);
    let (code, repo) = (a.code.clone(), a.repo.clone());
    let checking = tokio::spawn(async move {
        let settings = code.settings(&repo).await;
        let cs = code.store.resolve(&repo.id, &c.head).unwrap().unwrap();
        let numbers = [c.number];
        let job = code_control::ci::Job { repo: &repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: None, base: None, only: None, probe: false, changes: &numbers, rerun: None, look: false };
        code.ci_check(&job, &*runner, &|| true, &|_| {}).await.unwrap()
    });
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("the check to start");
    let n = until(
        "the owed run's record",
        10,
        || a.code.db.ci_runs(&a.repo.id, &code_control::ci::RunFilter { limit: 5, ..Default::default() }).unwrap().into_iter().find(|r| r.status == "running").map(|r| r.number),
    )
    .await;
    let (s, v) = api(&a.code, "POST", &format!("/v1/code/repos/acme/web/ci/runs/{n}/cancel")).await;
    assert_eq!(s, 409, "{v}");
    iso.release.notify_one();
    checking.await.unwrap();
}

/// A run waiting to start (behind a check it needs) is followed until it runs, and one cancelled
/// while it waits never starts and costs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_run_is_followed_once_it_starts_and_cancelled_before_it_does() {
    use std::sync::atomic::Ordering::SeqCst;
    let toml = "[checks.a]\nimage = \"busybox\"\nrun = \"true\"\n[checks.b]\nimage = \"busybox\"\nrun = \"true\"\nneeds = [\"a\"]\n";
    let a = app(false, toml).await;
    let iso = Arc::new(FakeIsolation::default());
    let runner: Arc<dyn Runner> = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2));
    // Followed: b waits for a, then runs; its follower gets its output and the end.
    iso.hold.store(true, SeqCst);
    let c1 = a.change(json!({ "src/x": { "content": "1" } })).await;
    let checking = check_change(&a, runner.clone(), &c1);
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("a to start");
    let b = until_run(&a, &c1, "b", "b's record", |r| r["status"] == "queued").await;
    let path = format!("/v1/code/repos/acme/web/ci/runs/{}/log/stream", b["number"]);
    let res = tower::ServiceExt::oneshot(code_control::api::router(a.code.clone()), axum::http::Request::builder().uri(&path).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    let follower = tokio::spawn(async move { String::from_utf8_lossy(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).into_owned() });
    tokio::time::sleep(Duration::from_millis(400)).await;
    iso.hold.store(false, SeqCst);
    iso.release.notify_one();
    checking.await.unwrap();
    let streamed = tokio::time::timeout(Duration::from_secs(20), follower).await.unwrap().unwrap();
    assert!(streamed.contains("ran") && streamed.contains("event: end") && streamed.contains("\"success\""), "{streamed}");
    // Cancelled while it waits: it never starts.
    iso.hold.store(true, SeqCst);
    let before = iso.attaches.load(SeqCst);
    let c2 = a.change(json!({ "src/y": { "content": "2" } })).await;
    let checking = check_change(&a, runner, &c2);
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("a to start");
    let b = until_run(&a, &c2, "b", "b's record", |r| r["status"] == "queued").await;
    let (s, v) = api(&a.code, "POST", &format!("/v1/code/repos/acme/web/ci/runs/{}/cancel", b["number"])).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!((v["status"].as_str(), v["cost"]["charged_to"].as_str()), (Some("cancelled"), Some("none")), "{v}");
    iso.hold.store(false, SeqCst);
    iso.release.notify_one();
    let checks = checking.await.unwrap();
    assert_eq!(checks.iter().find(|k| k.name == "b").unwrap().status, CheckStatus::Cancelled);
    assert_eq!(iso.attaches.load(SeqCst), before + 1, "only a ran");
}

/// A repo keeps its newest runs and none past their age: older ones go, their logs first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_past_what_a_repo_keeps_are_pruned_with_their_logs() {
    let a = app_with(false, TOML, |c| c.ci_runs.keep_runs = 2).await;
    let runner: Arc<dyn Runner> = Arc::new(code_preview::CheckRunner::new(Arc::new(FakeIsolation::default()), 2));
    for i in 0..3 {
        let c = a.change(json!({ "src/x": { "content": i.to_string() } })).await;
        check_change(&a, runner.clone(), &c).await.unwrap();
    }
    let numbers = |a: &App| a.code.db.ci_runs(&a.repo.id, &code_control::ci::RunFilter { limit: 50, ..Default::default() }).unwrap().into_iter().map(|r| r.number).collect::<Vec<_>>();
    assert_eq!(numbers(&a), [3, 2, 1]);
    let (s, _) = api(&a.code, "GET", "/v1/code/repos/acme/web/ci/runs/1/log").await;
    assert_eq!(s, 200);
    a.code.ci_prune(&a.repo.id).await;
    assert_eq!(numbers(&a), [3, 2], "the newest two");
    assert_eq!(a.code.stored_log_bytes(&a.repo.id, 1).await, 0, "the pruned run's log went");
    assert!(a.code.stored_log_bytes(&a.repo.id, 2).await > 0);
    // Past its age, however few.
    a.code.db.sql().execute("UPDATE ci_runs SET created_at = 0 WHERE repo_id = ? AND number = 2", code_sql::params![a.repo.id]).unwrap();
    a.code.ci_prune(&a.repo.id).await;
    assert_eq!(numbers(&a), [3]);
}

/// roll secrets that take a while to answer (they yield): the log's writer is going meanwhile.
struct SlowSecrets(&'static str);

#[async_trait]
impl code_control::SecretEnv for SlowSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        Ok(vec![("TOKEN".into(), self.0.into())])
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
}

/// The run's log is going (its writer flushes every second) while roll secrets takes its time;
/// the job prints its secret at once. The stored log, a follower and the summary are masked: the
/// log takes nothing until it has the values.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_log_takes_nothing_until_it_has_the_secret_values() {
    const SECRET: &str = "slow-secret-value-42";
    let a = app(false, SECRETS_TOML).await;
    let iso = Arc::new(FakeIsolation::default());
    // Longer than what the masker holds back, so some of it is stored while the job is held.
    let first = "starting up: a line long enough to pass what the masker holds back\n";
    *iso.before.lock() = vec![format!("{first}token {SECRET}\n").into_bytes()];
    *iso.after.lock() = vec![format!("again {SECRET}\n").into_bytes()];
    iso.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2).with_secrets(Arc::new(SlowSecrets(SECRET))));
    let c = a.change(json!({ "src/x": { "content": "1" } })).await;
    let checking = check_change(&a, runner, &c);
    tokio::time::timeout(Duration::from_secs(20), iso.attached.notified()).await.expect("the check to start");
    let run = until_run(&a, &c, "test", "the first output stored", |r| r["log"]["bytes"].as_u64().unwrap_or(0) > 0).await;
    let n = run["number"].as_i64().unwrap();
    let req = axum::http::Request::builder().uri(format!("/v1/code/repos/acme/web/ci/runs/{n}/log/stream")).body(axum::body::Body::empty()).unwrap();
    let res = tower::ServiceExt::oneshot(code_control::api::router(a.code.clone()), req).await.unwrap();
    let follower = tokio::spawn(async move { String::from_utf8_lossy(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).into_owned() });
    tokio::time::sleep(Duration::from_millis(200)).await;
    iso.release.notify_one();
    checking.await.unwrap();
    let streamed = tokio::time::timeout(Duration::from_secs(20), follower).await.unwrap().unwrap();
    let (_, log) = api(&a.code, "GET", &format!("/v1/code/repos/acme/web/ci/runs/{n}/log")).await;
    let (_, run) = api(&a.code, "GET", &format!("/v1/code/repos/acme/web/ci/runs/{n}")).await;
    assert_eq!(log["text"].as_str(), Some(format!("{first}token ***\nagain ***\n").as_str()), "{log}");
    // The follower's pieces, joined: what was stored.
    let followed: String = streamed
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter_map(|v| v["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(followed, format!("{first}token ***\nagain ***\n"), "{streamed}");
    assert!(!streamed.contains("slow-secret"), "{streamed}");
    assert!(!run["summary"].as_str().unwrap().contains("slow-secret") && run["log"]["incomplete"] == false, "{run}");
}

/// A runner that prints before it gives the log its values, then gives them twice.
struct PrintsFirst;

#[async_trait]
impl Runner for PrintsFirst {
    async fn plan(&self, _: &RepoRow, _: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        Ok(vec![code_preview::runner::queued("test")])
    }
    async fn run(&self, _: &RepoRow, _: Option<&Change>, _: &Tree<'_>, check: &Check, log: &code_control::ci::RunLog) -> anyhow::Result<Ran> {
        log.write(b"early misused-secret-1\n");
        log.mask(&["misused-secret-1".to_string()]);
        log.write(b"late misused-secret-1\n");
        log.mask(&["misused-secret-1".to_string()]);
        log.write(b"later misused-secret-1\n");
        // A refused log still has the values that came after: an error it masks masks them.
        let said = log.mask_text("ok, said misused-secret-1");
        Ok(Check { status: CheckStatus::Success, summary: Some(said), ..check.clone() }.into())
    }
}

/// Output before the values (a runner's bug) can't be masked: none of it, nor what follows, is
/// stored, and the log says it's incomplete, and why, in its one line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn output_before_the_values_is_never_stored() {
    let a = app(false, TOML).await;
    let c = a.change(json!({ "src/x": { "content": "1" } })).await;
    check_change(&a, Arc::new(PrintsFirst), &c).await.unwrap();
    let run = run_of(&a, &c, "test").await;
    let n = run["number"].as_i64().unwrap();
    let (_, log) = api(&a.code, "GET", &format!("/v1/code/repos/acme/web/ci/runs/{n}/log")).await;
    assert!(!log["text"].as_str().unwrap().contains("misused-secret"), "{log}");
    assert_eq!(run["summary"], "ok, said ***", "{run}");
    let said = code_control::ci::logs::short_marker(run["log"]["short_why"].as_str().unwrap());
    assert_eq!((run["log"]["incomplete"].as_bool(), log["text"].as_str()), (Some(true), Some(said.as_str())), "{run}");
    assert_eq!(a.code.stored_log_bytes(&a.repo.id, n).await, said.len() as u64);
}

/// roll CI on an owner's own machine (docs/code/ci-runners.md): with a runner enabled for the
/// repo, the merge queue's batch goes to it through the real runner (`ci_runner`, its fake
/// engine) over a real link, its pass lands the change, the record names the runner, and nothing
/// ran on roll's own (the isolation was never attached).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_runs_on_the_owners_runner_and_lands() {
    let a = app_with(false, TOML, |c| c.ci_runners.lease = Duration::from_secs(3)).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let router = code_control::api::router(a.code.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::new();
    let reg: Value = http.post(format!("{api}/v1/code/owners/acme/ci/runners")).json(&json!({ "name": "box" })).send().await.unwrap().json().await.unwrap();
    let token = reg["token"].as_str().unwrap().to_string();
    let r = http.put(format!("{api}/v1/code/repos/acme/web/ci/runners/box")).json(&json!({})).send().await.unwrap();
    assert!(r.status().is_success());
    let state = tempfile::tempdir().unwrap();
    let cfg = ci_runner::Config { api: api.clone(), token, slots: 2, state: state.path().to_path_buf(), version: "test".into(), engine: ci_runner::Engine::Fake, watch: true, machine: None };
    tokio::spawn(async move { ci_runner::up(cfg, |e| eprintln!("runner: {e:?}"), std::future::pending()).await });
    let iso = Arc::new(FakeIsolation::default());
    let runner = Arc::new(code_preview::CheckRunner::new(iso.clone(), 2));
    a.code.set_runner(runner.clone());
    Service::new(a.code.clone(), runner).start();
    until("the runner's link", 10, || {
        let rs = code_control::ci_runners::store::runners(a.code.db.sql(), &a.repo.owner_id).unwrap();
        rs.iter().any(|r| r.seen_until > code_sql::now_ms()).then_some(())
    })
    .await;
    a.code.update_repo(&code_control::Caller::Admin, "acme", "web", &json!({ "land_policy": "queue" })).await.unwrap();
    a.code.start_queues().unwrap();
    let c = a.change(json!({ "src/main": { "content": "two" } })).await;
    a.enqueue(&c).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while a.landed(&c).is_none() {
        if Instant::now() > deadline {
            let runs = a.code.db.ci_runs(&a.repo.id, &code_control::ci::RunFilter { limit: 100, ..Default::default() }).unwrap();
            let runs: Vec<String> = runs.iter().map(|r| format!("{} {} {} {:?} {:?} {:?}", r.number, r.stage, r.status, r.outcome, r.runner, r.summary)).collect();
            let jobs: Vec<(String, String, i64, String)> = a.code.db.sql().query("SELECT id, state, attempt, check_name FROM ci_runner_jobs", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
            panic!("the change never landed: {:?}\nruns: {runs:#?}\njobs: {jobs:?}", a.get(&c.id).state);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(iso.attaches.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing ran on roll's own runner");
    let runs = a.code.db.ci_runs(&a.repo.id, &code_control::ci::RunFilter { limit: 100, ..Default::default() }).unwrap();
    let ran = runs.iter().find(|r| r.outcome.as_deref() == Some("passed")).expect("a run that passed");
    assert_eq!(ran.runner.as_ref().map(|r| r.1.as_str()), Some("box"), "{ran:?}");
    assert_eq!((ran.charged_to.as_deref(), ran.price_nanos), (Some("none"), Some(0)));
    assert!(ran.summary.as_deref().unwrap_or_default().contains("on runner box"), "{:?}", ran.summary);
}

/// Which databases are at home in a project of which repository's names; `down`: nobody can tell.
#[derive(Default)]
struct FakeHomes {
    of: Mutex<Vec<(String, String)>>,
    down: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl code_preview::Homes for FakeHomes {
    async fn at_home(&self, repo: &[String], db: code_preview::Database<'_>) -> anyhow::Result<bool> {
        anyhow::ensure!(!self.down.load(std::sync::atomic::Ordering::SeqCst), "the workspace doesn't answer");
        let (code_preview::Database::Postgres(id) | code_preview::Database::Redis(id)) = db;
        Ok(self.of.lock().iter().any(|(r, d)| d == id && repo.contains(r)))
    }
}

/// roll code's own previews over a real roll Redis, with nothing that runs a container.
struct Data {
    a: App,
    redis: Arc<redis_control::Control>,
    homes: Arc<FakeHomes>,
    previews: Arc<code_preview::Previews>,
}

impl Data {
    async fn new() -> Data {
        let a = app(false, TOML).await;
        let home = a._dir.path().join("redis");
        let objects = redis_server::persist::Objects::new(&StorageConfig::Local(a._dir.path().join("redis-objects"))).unwrap();
        let redis = redis_control::Control::new(redis_control::RedisConfig::local(home), objects).await.unwrap();
        let homes = Arc::new(FakeHomes::default());
        let data = code_preview::RollData::new(None, Some(redis.clone()), homes.clone());
        let previews = code_preview::Previews::new(code_preview::PreviewConfig::default(), Some(Arc::new(data)), Arc::new(FakeIsolation::default()));
        previews.attach(&a.code);
        a.code.set_preview_backend(previews.clone());
        Data { a, redis, homes, previews }
    }

    fn db(&self, name: &str) -> String {
        self.redis.create(name, Default::default()).unwrap().id
    }

    /// A change whose roll.toml has `line` in `[preview]`, with its preview.
    async fn change(&self, line: &str) -> Change {
        let toml = format!("{TOML}\n[preview]\nimage = \"busybox\"\nrun = \"true\"\nport = 8080\n{line}\n");
        let c = self.a.change(json!({ "roll.toml": { "content": toml } })).await;
        self.a.code.create_preview(&self.a.repo(), &c).await.unwrap()
    }

    /// What a visitor of `c`'s preview reads. It never starts: nothing here runs a container.
    async fn visit(&self, c: &Change) -> String {
        use tower::ServiceExt;
        let router = axum::Router::new().layer(axum::middleware::from_fn_with_state(self.previews.clone(), code_preview::route));
        let host = self.previews.url(&c.id).trim_start_matches("http://").to_string();
        let req = axum::http::Request::get("/").header("host", host).body(axum::body::Body::empty()).unwrap();
        let body = router.oneshot(req).await.unwrap().into_body();
        String::from_utf8(axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec()).unwrap()
    }

    /// Why `c`'s preview didn't start, as the change says it.
    async fn why(&self, c: &Change) -> String {
        self.visit(c).await;
        self.a.get(&c.id).preview.unwrap().error.unwrap()
    }

    /// `c` with a preview whose record names Redis database `id`, a copy of `parent`.
    async fn recorded(&self, c: &Change, id: &str, parent: Option<&String>) -> Change {
        let c = self.a.code.create_preview(&self.a.repo(), &self.a.get(&c.id)).await.unwrap();
        let mut p = c.preview.clone().unwrap();
        p.redis = Some(code_control::model::PreviewRedis { db_id: id.into(), parent_id: parent.cloned() });
        self.a.code.report_environment(&c.id, Some(&p)).unwrap();
        self.a.get(&c.id)
    }

    fn named(&self, c: &Change) -> Option<redis_control::store::RedisDb> {
        self.redis.store.db_by_name(&format!("preview-{}", c.id)).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_copies_its_repositorys_databases() {
    let d = Data::new().await;
    let (own, other) = (d.db("own"), d.db("other"));
    d.homes.of.lock().push(("acme/web".into(), own.clone()));
    let refused = "that this repository's previews can't copy";

    // Another's, and one that doesn't exist: the same words, and nothing is made.
    let pages = [d.visit(&d.change(&format!("redis = \"{other}\"")).await).await, d.visit(&d.change("redis = \"rdb_nosuchdatabase\"").await).await];
    assert!(pages[0].contains(refused), "{}", pages[0]);
    assert_eq!(pages[0], pages[1]);
    // Postgres is asked about first too (it isn't even on here).
    let page = d.visit(&d.change("postgres = \"prj_other\"").await).await;
    assert!(page.contains(refused) && !page.contains("is off on this node"), "{page}");
    // Its own that's gone, and another by the name of that id.
    d.homes.of.lock().push(("acme/web".into(), "rdb_gone0000000000".into()));
    let taken = d.db("rdb_gone0000000000");
    assert_eq!(d.visit(&d.change("redis = \"rdb_gone0000000000\"").await).await, pages[0]);
    d.redis.delete(&taken).await.unwrap();
    // Nobody can tell: no copy of its own either.
    d.homes.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let c = d.change(&format!("redis = \"{own}\"")).await;
    assert!(d.visit(&c).await.contains(refused));
    assert_eq!(d.redis.list().unwrap().len(), 2, "nothing was copied");

    // Its own is copied, the copy found again on the next visit, and deleted with the preview.
    d.homes.down.store(false, std::sync::atomic::Ordering::SeqCst);
    let (page, why) = (d.visit(&c).await, d.why(&c).await);
    assert!(why.contains("no previews here") && why.contains("what the app printed"), "it got as far as its container: {why}");
    // The page is anybody's who has its address: it says neither.
    assert!(page.contains("The change says why.") && !page.contains("no previews here") && !page.contains("what the app printed"), "{page}");
    let copy = d.named(&c).expect("a copy");
    assert_eq!(copy.parent_id.as_deref(), Some(own.as_str()));
    assert!(d.why(&c).await.contains("no previews here"));
    assert_eq!(d.named(&c).map(|r| r.id), Some(copy.id));
    d.a.code.delete_preview(&d.a.repo(), &d.a.get(&c.id)).await.unwrap();
    assert_eq!(d.redis.list().unwrap().len(), 2, "the copy went");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_leaves_a_database_of_its_name_that_isnt_its_copy() {
    let d = Data::new().await;
    let (own, other) = (d.db("own"), d.db("other"));
    d.homes.of.lock().push(("acme/web".into(), own.clone()));
    let c = d.change(&format!("redis = \"{own}\"")).await;
    let name = format!("preview-{}", c.id);
    // A copy of another database, under the name this preview's would have.
    let found = d.redis.branch(&other, &name, None).await.unwrap();
    let page = d.visit(&c).await;
    assert!(page.contains("isn't a copy of the one roll.toml names"), "{page}");

    // It stays when the preview goes, even if the preview's record names it: a copy of another
    // database, or no copy at all.
    d.a.code.delete_preview(&d.a.repo(), &d.a.get(&c.id)).await.unwrap();
    for (id, parent) in [(&found.id, Some(&own)), (&other, None), (&own, None), (&own, Some(&own))] {
        d.previews.delete(&d.a.repo(), &d.recorded(&c, id, parent).await).await.unwrap();
    }
    assert_eq!(d.redis.list().unwrap().len(), 3, "none was deleted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_previews_copy_goes_with_it_wherever_its_database_is_by_then() {
    let d = Data::new().await;
    let own = d.db("own");
    d.homes.of.lock().push(("acme/web".into(), own.clone()));
    // Records from before previews kept what they copied hold no parent.
    for keeps_parent in [true, false] {
        let c = d.change(&format!("redis = \"{own}\"")).await;
        assert!(d.why(&c).await.contains("no previews here"));
        let copy = d.named(&c).expect("a copy").id;
        assert_eq!(d.a.get(&c.id).preview.unwrap().redis.unwrap().parent_id.as_ref(), Some(&own));
        if !keeps_parent {
            d.recorded(&c, &copy, None).await;
        }
        // The database left the repository's project: the preview doesn't start on its copy again.
        let had = std::mem::take(&mut *d.homes.of.lock());
        assert!(d.visit(&c).await.contains("that this repository's previews can't copy"));
        assert!(d.named(&c).is_some());
        d.a.code.delete_preview(&d.a.repo(), &d.a.get(&c.id)).await.unwrap();
        assert!(d.named(&c).is_none(), "the copy went");
        *d.homes.of.lock() = had;
    }
    assert_eq!(d.redis.list().unwrap().len(), 1, "its database stays");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renamed_repository_keeps_its_previews_databases() {
    let d = Data::new().await;
    let (a, admin) = (&d.a, code_control::Caller::Admin);
    let own = d.db("own");
    d.homes.of.lock().push(("acme/web".into(), own.clone()));
    a.code.update_repo(&admin, "acme", "web", &json!({ "name": "site" })).await.unwrap();
    let c = d.change(&format!("redis = \"{own}\"")).await;
    assert!(d.why(&c).await.contains("no previews here"));
    assert!(d.named(&c).is_some(), "copied by the name its project has it by");

    // Another repository takes the old name: it's that one's now.
    let names = |r: &RepoRow| code_preview::preview::names_of(&a.code, r).unwrap();
    assert_eq!(names(&a.repo()), ["acme/site", "acme/web"]);
    let new = a.code.create_repo(&admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    assert_eq!(names(&a.repo()), ["acme/site"]);
    assert_eq!(names(&new), ["acme/web"]);
    // Handed over: the old owner's names stay behind.
    a.code.create_owner(&admin, "globex", code_control::model::OwnerKind::Org, None).unwrap();
    a.code.transfer_repo(&admin, "acme", "site", "globex").unwrap();
    assert_eq!(names(&a.repo()), ["globex/site"]);
}
