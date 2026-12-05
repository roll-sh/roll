//! What triggers checks and previews, with a fake runner (no Docker): checks on every change
//! head with stale results dropped, post-merge runs that coalesce, `broken-main` items opening
//! once and closing on green, a broken roll.toml, repos without roll.toml, previews created and
//! removed with their change, and checks resumed after a restart.

use async_trait::async_trait;
use code_control::model::{Change, Check, CheckStatus, Preview, PreviewState, RepoRow};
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
/// milliseconds in `delay`, and records which change it ran for and the tree's `n` (and, in
/// `untrusted`, the `n` of trees it was told aren't the repo's own).
#[derive(Default)]
struct FakeRunner {
    plans: Mutex<usize>,
    runs: Mutex<Vec<(Option<String>, String)>>,
    untrusted: Mutex<Vec<String>>,
}

async fn read(tree: &Tree<'_>, name: &str) -> String {
    String::from_utf8_lossy(&tree.read(name).await.unwrap().unwrap_or_default()).trim().to_string()
}

#[async_trait]
impl Runner for FakeRunner {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        *self.plans.lock() += 1;
        if read(tree, "roll.toml").await.contains("broken-config") {
            anyhow::bail!("roll.toml: unknown key `broken-config`");
        }
        Ok(vec![Check { name: "test".into(), status: CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None }])
    }

    async fn run(&self, _repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check) -> anyhow::Result<Ran> {
        if let Ok(ms) = read(tree, "delay").await.parse::<u64>() {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        let n = read(tree, "n").await;
        if !tree.trusted {
            self.untrusted.lock().push(n.clone());
        }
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
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
    let runner = Arc::new(FakeRunner::default());
    code.create_owner(&code_control::Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&code_control::Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    if start {
        Service::new(code.clone(), runner.clone()).start();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let a = App { code, runner, repo, _dir: dir };
    if !toml.is_empty() {
        a.land(json!({ "roll.toml": { "content": toml }, "status": { "content": "pass" } })).await;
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
    a.code.report_check(&interrupted, &json!({ "name": "test", "status": "running", "source": "runner" })).unwrap();
    a.code.report_check(&finished, &json!({ "name": "test", "status": "success", "source": "runner" })).unwrap();
    a.code.report_check(&external, &json!({ "name": "ci", "status": "running" })).unwrap();

    Service::new(a.code.clone(), a.runner.clone()).recover();
    until("the interrupted change's check", 10, || {
        a.get(&interrupted.id).checks.iter().any(|k| k.name == "test" && k.status == CheckStatus::Success).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ran: Vec<String> = a.runner.runs.lock().iter().map(|(_, n)| n.clone()).collect();
    assert_eq!(ran, ["i"], "finished checks and external checks aren't re-run");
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
        code_preview::pool::Finished { end: code_preview::pool::End::Exited(0), prepare: Duration::ZERO, run: Duration::ZERO }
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
    let config = code_preview::PoolConfig { node: Size { millicpus: 3000, memory_mb: 65536 }, disk_mb: 1 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000 };
    let pool = code_preview::Pool::new(backend.clone(), config);
    let runner = code_preview::CheckRunner::pooled(Arc::new(code_preview::docker::Docker), pool.clone());
    let cs = a.code.head(&a.repo).unwrap().unwrap();
    let tree = Tree { code: &a.code, repo: &a.repo.id, cs, stage: code_control::Stage::Change, trusted: true };
    let run = |n: &'static str| {
        let (runner, tree, repo) = (&runner, &tree, &a.repo);
        async move { runner.run(repo, None, tree, &code_preview::runner::queued(n)).await.unwrap().check }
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

/// Containers that start at once: `prepare` fails with `fail` when set, and `attach` waits for
/// `release` (and says when it's begun) before the job exits 0.
#[derive(Default)]
struct FakeIsolation {
    fail: Mutex<Option<fn() -> anyhow::Error>>,
    attached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    hold: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl code_preview::Isolation for FakeIsolation {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn prepare(&self, _job: &code_preview::Job, tree: &Path) -> anyhow::Result<()> {
        assert!(tree.join("roll.toml").exists(), "the tree is checked out to copy");
        match *self.fail.lock() {
            Some(e) => Err(e()),
            None => Ok(()),
        }
    }
    async fn attach(&self, _name: &str, tail: Arc<Mutex<code_preview::docker::Tail>>) -> anyhow::Result<i32> {
        tail.lock().push(b"ran\n");
        if self.hold.load(std::sync::atomic::Ordering::SeqCst) {
            self.attached.notify_one();
            self.release.notified().await;
        }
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
    runner.run(&a.repo, None, &tree, &code_preview::runner::queued("test")).await.unwrap()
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
        runner.run(&repo, None, &tree, &code_preview::runner::queued("test")).await.unwrap()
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
    let config = code_preview::PoolConfig { node: Size { millicpus: 2000, memory_mb: 65536 }, disk_mb: 1 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000 };
    let pool = code_preview::Pool::new(backend.clone(), config);
    let secrets = Arc::new(CountingSecrets::default());
    let runner = Arc::new(code_preview::CheckRunner::pooled(Arc::new(code_preview::docker::Docker), pool).with_secrets(secrets.clone()));
    let cs = a.code.head(&a.repo).unwrap().unwrap();
    let run = |n: &'static str| {
        let (runner, code, repo) = (runner.clone(), a.code.clone(), a.repo.clone());
        tokio::spawn(async move {
            let tree = Tree { code: &code, repo: &repo.id, cs, stage: code_control::Stage::Change, trusted: true };
            runner.run(&repo, None, &tree, &code_preview::runner::queued(n)).await.unwrap()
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
