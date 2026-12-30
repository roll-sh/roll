//! The merge queue, with a fake runner (no Docker): batches land together in FIFO order, lanes,
//! bisecting red batches to their culprits, conflicts ejected, the default branch moving
//! under a batch, pause and resume, dequeueing mid-test, restart recovery (in-flight and
//! landing), git pushes queued, admin bypass audited, blockers, reverts, and
//! 2,000 changes through the queue with random culprits.

mod common;

use async_trait::async_trait;
use axum::http::StatusCode;
use code_control::model::{Change, Check, CheckStatus, DecisionKind, RepoRow};
use code_control::{Caller, Ran, Runner, Stage, Tree};
use common::{App, app, git, git_raw, open_in, write};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

const P: &str = "/v1/code/repos/acme/api";

fn toml(extra: &str) -> String {
    format!("[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n{extra}")
}

/// Plans every `[checks.*]` in roll.toml. A check fails when the tree has a `bad/` directory,
/// or a `bad-<check>` file (just that check). With a gate, each run waits for a permit.
#[derive(Default)]
struct QueueRunner {
    plans: AtomicUsize,
    runs: AtomicUsize,
    gate: Option<Arc<Semaphore>>,
    /// Plans that fail outright (the runner broke) before planning works again.
    fail_plans: AtomicUsize,
    /// Each run's stage and whether its tree was all the repo's own.
    seen: parking_lot::Mutex<Vec<(Stage, bool)>>,
    /// Runs that fail whatever the tree (a flaky check) before runs go by the tree again.
    flaky: AtomicUsize,
    /// Milliseconds each plan takes (3 s for a tree with a `slow-plan` file).
    plan_delay_ms: AtomicUsize,
    /// The checks it ran, in order.
    names: parking_lot::Mutex<Vec<String>>,
    /// Runs it couldn't do (a tree with a `runner-broken` file: the runner errs).
    errors: AtomicUsize,
    /// roll's runner can't run anything (an `Err` from every `run`).
    broken: std::sync::atomic::AtomicBool,
    /// Runs roll's runner can't do (whatever the tree) before it can again: an outage ending.
    fail_runs: AtomicUsize,
    /// Every check fails on every tree (a mutable image tag that moved).
    all_bad: std::sync::atomic::AtomicBool,
    /// Repos whose kept state the runner was told to drop.
    dropped: parking_lot::Mutex<Vec<String>>,
    /// What its passing runs say they used (none: they weren't watched).
    uses: parking_lot::Mutex<Option<ci_watch::Report>>,
}

impl QueueRunner {
    fn gated() -> (Arc<QueueRunner>, Arc<Semaphore>) {
        let gate = Arc::new(Semaphore::new(0));
        (Arc::new(QueueRunner { gate: Some(gate.clone()), ..QueueRunner::default() }), gate)
    }
}

#[async_trait]
impl Runner for QueueRunner {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        self.plans.fetch_add(1, Ordering::SeqCst);
        let slow = tree.code.store.entry(tree.repo, &tree.cs, "slow-plan")?.is_some();
        let delay = if slow { 3000 } else { self.plan_delay_ms.load(Ordering::SeqCst) };
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
        }
        if self.fail_plans.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            anyhow::bail!("the runner is down");
        }
        let text = String::from_utf8_lossy(&tree.read("roll.toml").await?.unwrap_or_default()).into_owned();
        Ok(text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("[checks.").and_then(|r| r.strip_suffix(']')))
            .map(|name| Check {
                name: name.into(),
                status: CheckStatus::Queued,
                source: "runner".into(),
                url: None,
                summary: None,
                started_at: None,
                finished_at: None,
                decision: None,
                diagnosis: None,
            })
            .collect())
    }

    async fn run(&self, _repo: &RepoRow, _change: Option<&Change>, tree: &Tree<'_>, check: &Check, _log: &code_control::ci::RunLog) -> anyhow::Result<Ran> {
        if let Some(g) = &self.gate {
            g.acquire().await?.forget();
        }
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().push((tree.stage, tree.trusted));
        self.names.lock().push(check.name.clone());
        let store = &tree.code.store;
        // roll's runner can't run anything: its side (`Cause::Roll`).
        if self.broken.load(Ordering::SeqCst) || self.fail_runs.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            self.errors.fetch_add(1, Ordering::SeqCst);
            let k = Check { status: CheckStatus::Failure, summary: Some("the Docker daemon didn't answer".into()), ..check.clone() };
            return Ok(Ran::couldnt_run(k, code_control::Cause::Roll, None));
        }
        // What the check's table asks for can't run (the file says which part: `image`,
        // `size`, anything else the whole table): the runner says `Spec`, and roll CI decides
        // whose it is.
        if store.entry(tree.repo, &tree.cs, "unrunnable")?.is_some() {
            let about = match String::from_utf8_lossy(&tree.read("unrunnable").await?.unwrap_or_default()).trim() {
                "image" => Some(code_control::About::Image),
                "size" => Some(code_control::About::Size),
                _ => None,
            };
            let k = Check { status: CheckStatus::Failure, summary: Some("the registry says the image doesn't exist".into()), ..check.clone() };
            return Ok(Ran::couldnt_run(k, code_control::Cause::Spec, about));
        }
        // roll's runner can't run this tree (`runner-fixed` in it too undoes that), or this one
        // check of it (`runner-broken-<check>`).
        if (store.entry(tree.repo, &tree.cs, "runner-broken")?.is_some() && store.entry(tree.repo, &tree.cs, "runner-fixed")?.is_none())
            || store.entry(tree.repo, &tree.cs, &format!("runner-broken-{}", check.name))?.is_some()
        {
            self.errors.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("couldn't pull the image");
        }
        let flake = self.flaky.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
        let bad = flake
            || self.all_bad.load(Ordering::SeqCst)
            || store.entry(tree.repo, &tree.cs, "bad")?.is_some_and(|e| e.is_tree())
            || store.entry(tree.repo, &tree.cs, &format!("bad-{}", check.name))?.is_some()
            || store.entry(tree.repo, &tree.cs, &format!("src/bad-{}", check.name))?.is_some();
        let mut ran: Ran = Check {
            status: if bad { CheckStatus::Failure } else { CheckStatus::Success },
            summary: Some(if bad { format!("{}: 1 test failed", check.name) } else { "ok".into() }),
            ..check.clone()
        }
        .into();
        ran.used = self.uses.lock().clone().filter(|_| !bad);
        Ok(ran)
    }

    fn validate(&self, text: &str) -> Option<String> {
        text.contains("timeout = \"").then(|| "roll.toml [checks.ci]: timeout must be a number of seconds".into())
    }

    async fn drop_repo(&self, repo: &str) {
        self.dropped.lock().push(repo.to_string());
    }
}

/// acme/api with roll.toml on main, the queue policy and `runner`. Queues aren't started.
async fn queue_app(extra_toml: &str, runner: Arc<QueueRunner>) -> App {
    let a = app(None);
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml(extra_toml) }, "README.md": { "content": "# api\n" } } }))).await;
    let r = a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    assert_eq!(r["land_policy"], "queue");
    a.code.set_runner(runner);
    a
}

async fn change(a: &App, title: &str, files: Value) -> Value {
    a.ok("POST", &format!("{P}/changes"), Some(json!({ "title": title, "message": title, "files": files }))).await
}

async fn enqueue(a: &App, c: &Value, lane: &str) -> Value {
    let id = c["id"].as_str().unwrap();
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{id}/enqueue"), Some(json!({ "lane": lane })), None).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    v
}

fn id(c: &Value) -> String {
    c["id"].as_str().unwrap().to_string()
}

/// Subjects of main's first-parent history, oldest first.
async fn main_log(a: &App) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let q = cursor.as_ref().map(|c| format!("&cursor={c}")).unwrap_or_default();
        let v = a.ok("GET", &format!("{P}/log?rev=main&limit=500{q}"), None).await;
        for item in v["items"].as_array().unwrap() {
            out.push(item["message"].as_str().unwrap().lines().next().unwrap().to_string());
        }
        match v["cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
    }
    out.reverse();
    out
}

async fn queue(a: &App) -> Value {
    a.ok("GET", &format!("{P}/queue"), None).await
}

/// Poll the queue until `f` holds (30 s at most).
async fn wait_queue(a: &App, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..3000 {
        last = queue(a).await;
        if f(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("queue never got {what}: {last}");
}

async fn drained(a: &App) -> Value {
    wait_queue(a, "empty", |q| q["stats"]["depth"] == 0 && q["batch"].is_null()).await
}

async fn file(a: &App, path: &str) -> Option<String> {
    let (s, b) = a.raw("GET", &format!("{P}/blob/main/{path}"), None, None).await;
    (s == StatusCode::OK).then(|| String::from_utf8(b).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batches_land_together_in_fifo_order() {
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("", runner.clone()).await;
    // The last change is queued by a person: its landing is theirs (the rest are the admin's).
    let ada = a.code.create_user_owner("ada", "Ada").unwrap().unwrap();
    let ada = Caller::Owner { id: ada, name: "ada".into(), token: code_control::SESSION_TOKEN_NAME.into(), repos: Default::default(), orgs: Default::default(), bot: None };
    let repo = a.code.find_repo("acme", "api").unwrap();
    let mut ids = Vec::new();
    for i in 0..5 {
        let c = change(&a, &format!("change {i}"), json!({ format!("f/{i}"): { "content": format!("{i}\n") } })).await;
        let v = match i {
            4 => a.code.enqueue(&repo, &a.code.change_or_404(&id(&c)).unwrap(), code_control::model::Lane::Normal, &ada).await.unwrap(),
            // Squashed: the batch tests and lands its one commit.
            2 => {
                let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&c)), Some(json!({ "lane": "normal", "method": "squash" })), None).await;
                assert_eq!(s, StatusCode::ACCEPTED, "{v}");
                v
            }
            _ => enqueue(&a, &c, "normal").await,
        };
        assert_eq!(v["position"], i + 1);
        assert_eq!(v["change"]["state"], "queued");
        assert!(v["queue_id"].as_str().unwrap().starts_with("qe_"));
        ids.push(id(&c));
    }
    let q = queue(&a).await;
    assert_eq!(q["state"], "idle");
    assert_eq!(q["stats"]["depth"], 5);
    assert_eq!(a.ok("GET", P, None).await["stats"]["queue_depth"], 5, "the repo's queue depth counts the merge queue");
    assert_eq!(a.ok("GET", "/v1/code", None).await["stats"]["queue_depth"], 5);
    assert_eq!(q["entries"].as_array().unwrap().len(), 5);
    assert_eq!(q["entries"][0]["position"], 1);
    assert_eq!(q["entries"][0]["state"], "waiting");

    a.code.start_queues().unwrap();
    drained(&a).await;
    // One batch: one test.
    assert_eq!(runner.plans.load(Ordering::SeqCst), 1);
    let log = main_log(&a).await;
    let squashed = format!("change 2 (#{})", a.ok("GET", &format!("/v1/code/changes/{}", ids[2]), None).await["number"]);
    assert_eq!(&log[1..], ["change 0", "change 1", squashed.as_str(), "change 3", "change 4"]);
    for (i, id) in ids.iter().enumerate() {
        let c = a.wait_change(id, "landed").await;
        assert_eq!(c["queue"]["state"], "landed");
        assert_eq!(file(&a, &format!("f/{i}")).await.as_deref(), Some(format!("{i}\n").as_str()));
    }
    assert_eq!(a.ok("GET", "/v1/code/owners/ada/profile", None).await["totals"], json!({ "landings": 1, "agent_landings": 0, "changes": 0, "reviews": 0 }), "a queued change's landing counts for whoever queued it");
    let q = queue(&a).await;
    assert_eq!(q["stats"]["landed_1h"], 5);
    assert_eq!(q["recent"].as_array().unwrap().len(), 5);
    assert!(q["last_green"].as_str().unwrap().starts_with("cs_"));
    // Scratch refs never show up.
    let refs = a.ok("GET", &format!("{P}/refs"), None).await;
    assert!(refs.as_array().unwrap().iter().all(|r| !r["name"].as_str().unwrap().contains("roll")), "{refs}");
    // Every landing counted as a merge.
    let repo = a.ok("GET", P, None).await;
    assert_eq!(repo["stats"]["merges_today"], 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_red_batch_is_bisected_to_its_culprit() {
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("", runner.clone()).await;
    let mut ids = Vec::new();
    for i in 0..8 {
        let mut files = json!({ format!("f/{i}"): { "content": "x\n" } });
        if i == 5 {
            files["bad/5"] = json!({ "content": "breaks ci\n" });
        }
        let c = change(&a, &format!("change {i}"), files).await;
        enqueue(&a, &c, "normal").await;
        ids.push(id(&c));
    }
    a.code.start_queues().unwrap();
    drained(&a).await;
    let culprit = a.ok("GET", &format!("/v1/code/changes/{}", ids[5]), None).await;
    assert_eq!(culprit["state"], "open", "{culprit}");
    assert_eq!(culprit["queue"]["state"], "ejected");
    let err = culprit["queue"]["error"].as_str().unwrap();
    assert_eq!(err, "failed the queue's checks: ci", "the reason, one line");
    let out = culprit["queue"]["output"].as_str().unwrap();
    assert!(out.contains("ci:\nci: 1 test failed"), "the log tail is apart: {out}");
    // `recent` carries the same reason and output.
    let q = queue(&a).await;
    let recent = q["recent"].as_array().unwrap().iter().find(|e| e["change"] == ids[5].as_str()).unwrap().clone();
    assert_eq!(recent["error"], "failed the queue's checks: ci");
    assert!(recent["output"].as_str().unwrap().contains("1 test failed"), "{recent}");
    for (i, id) in ids.iter().enumerate().filter(|(i, _)| *i != 5) {
        let c = a.wait_change(id, "landed").await;
        assert_eq!(c["queue"]["state"], "landed", "change {i}");
    }
    assert_eq!(&main_log(&a).await[1..], ["change 0", "change 1", "change 2", "change 3", "change 4", "change 6", "change 7"]);
    assert_eq!(file(&a, "bad/5").await, None, "the culprit never reached main");
    // The batch halved after the failure, then grew back.
    let q = queue(&a).await;
    assert!(q["stats"]["batch_size"].as_u64().unwrap() <= 8);
    // Bisecting 8 takes log2(8) = 3 more tests (plus one of the head, never seen green before).
    assert!(runner.plans.load(Ordering::SeqCst) <= 1 + 3 + 1 + 2, "plans: {}", runner.plans.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_that_fails_on_main_too_doesnt_eject_anyone() {
    // `lint` is already red on main; the batch only has to not make things worse.
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n", runner.clone()).await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "break lint", "files": { "bad-lint": { "content": "1\n" } }, "bypass": true }))).await;
    let fix = change(&a, "unrelated", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &fix, "normal").await;
    a.code.start_queues().unwrap();
    a.wait_change(&id(&fix), "landed").await;
    // And a change that fixes lint gets through too.
    let fix = change(&a, "fix lint", json!({ "bad-lint": { "delete": true } })).await;
    enqueue(&a, &fix, "normal").await;
    a.wait_change(&id(&fix), "landed").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflicts_are_ejected_with_their_paths() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let x = change(&a, "x", json!({ "shared.txt": { "content": "from x\n" } })).await;
    let y = change(&a, "y", json!({ "shared.txt": { "content": "from y\n" } })).await;
    enqueue(&a, &x, "normal").await;
    enqueue(&a, &y, "normal").await;
    a.code.start_queues().unwrap();
    drained(&a).await;
    a.wait_change(&id(&x), "landed").await;
    let y = a.wait_change(&id(&y), "conflict").await;
    assert_eq!(y["conflict"]["paths"], json!(["shared.txt"]));
    assert_eq!(y["queue"]["state"], "ejected");
    assert!(y["queue"]["error"].as_str().unwrap().contains("shared.txt"));
    // Its timeline says it: queued, then taken out by the queue, why.
    let events = a.ok("GET", &format!("/v1/code/changes/{}/events", id(&y)), None).await;
    let kinds: Vec<&str> = events.as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["queued", "dequeued"], "{events}");
    assert!(events[1]["data"]["reason"].as_str().unwrap().contains("shared.txt"), "{events}");
    // Queued again unrevised (conflict → queued), it conflicts again.
    let again = enqueue(&a, &y, "normal").await;
    assert_eq!(again["change"]["state"], "queued");
    assert_ne!(again["queue_id"], y["queue"]["id"], "a new entry");
    wait_queue(&a, "the second ejection", |q| q["recent"][0]["id"] == again["queue_id"] && q["recent"][0]["state"] == "ejected").await;
    let y = a.wait_change(&id(&y), "conflict").await;
    // Revised on top of x, it goes through.
    let head = a.ok("GET", P, None).await["head"].clone();
    let y = a.ok("POST", &format!("/v1/code/changes/{}/revise", id(&y)), Some(json!({ "base": head, "message": "y again", "files": { "shared.txt": { "content": "from x and y\n" } } }))).await;
    assert_eq!(y["state"], "open");
    enqueue(&a, &y, "normal").await;
    a.wait_change(&id(&y), "landed").await;
    assert_eq!(file(&a, "shared.txt").await.as_deref(), Some("from x and y\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_batch_is_rebuilt_when_main_moves_under_it() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("", runner).await;
    let x = change(&a, "queued", json!({ "q": { "content": "q\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    let q = wait_queue(&a, "testing", |q| q["state"] == "testing" && q["batch"]["tip"].is_string() && !q["batch"]["checks"][0].is_null()).await;
    assert_eq!(q["batch"]["changes"], json!([id(&x)]));
    assert_eq!(q["entries"][0]["state"], "testing");
    assert_eq!(q["batch"]["checks"][0]["name"], "ci");
    // An admin lands straight on main meanwhile.
    let v = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "hotfix", "files": { "hot": { "content": "fix\n" } }, "bypass": true }))).await;
    assert_eq!(v["status"], "landed");
    gate.add_permits(100);
    a.wait_change(&id(&x), "landed").await;
    assert_eq!(&main_log(&a).await[1..], ["hotfix", "queued"]);
    let audit = a.ok("GET", &format!("{P}/audit"), None).await;
    assert_eq!(audit[0]["action"], "queue_bypass");
    assert_eq!(audit[0]["detail"]["ref"], "main");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bypass_needs_the_admin_token() {
    let a = common::app(Some("admin-secret"));
    let admin = Some("admin-secret");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), admin).await;
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "api" })), admin).await;
    assert!(s.is_success(), "{v}");
    a.req("PATCH", P, Some(json!({ "land_policy": "queue" })), admin).await;
    let token = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "agent" })), admin).await.1["token"].as_str().unwrap().to_string();
    let body = json!({ "message": "m", "files": { "a": { "content": "a\n" } }, "bypass": true });
    let (s, v) = a.req("POST", &format!("{P}/land"), Some(body.clone()), Some(&token)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    // Without bypass the owner's write is queued.
    let (s, v) = a.req("POST", &format!("{P}/land"), Some(json!({ "message": "m", "files": { "a": { "content": "a\n" } } })), Some(&token)).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["change"]["queue"]["enqueued_by"], "acme");
    let (s, v) = a.req("POST", &format!("{P}/land"), Some(body), admin).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, audit) = a.req("GET", &format!("{P}/audit"), None, admin).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(audit.as_array().unwrap().len(), 1);
    assert_eq!(audit[0]["actor"], "admin");
    // Anonymous can't read the audit log, or pause the queue.
    assert_eq!(a.req("GET", &format!("{P}/audit"), None, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(a.req("POST", &format!("{P}/queue/pause"), None, None).await.0, StatusCode::UNAUTHORIZED);
    // Anyone can look at a public repo's queue.
    assert_eq!(a.req("GET", &format!("{P}/queue"), None, None).await.0, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revising_or_closing_a_queued_change() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("", runner).await;
    let x = change(&a, "x", json!({ "x": { "content": "1\n" } })).await;
    let y = change(&a, "y", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &x, "normal").await;
    enqueue(&a, &y, "normal").await;
    a.code.start_queues().unwrap();
    wait_queue(&a, "testing", |q| q["state"] == "testing").await;
    // A revision keeps its place but the batch is retested with the new head.
    let x = a.ok("POST", &format!("/v1/code/changes/{}/revise", id(&x)), Some(json!({ "message": "x v2", "files": { "x": { "content": "2\n" } } }))).await;
    assert_eq!(x["state"], "queued");
    // Closing y takes it out.
    let y = a.ok("POST", &format!("/v1/code/changes/{}/close", id(&y)), None).await;
    assert_eq!(y["state"], "closed");
    let events = a.ok("GET", &format!("/v1/code/changes/{}/events", id(&y)), None).await;
    let kinds: Vec<&str> = events.as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["queued", "dequeued", "closed"], "{events}");
    gate.add_permits(1000);
    a.wait_change(&id(&x), "landed").await;
    assert_eq!(file(&a, "x").await.as_deref(), Some("2\n"));
    assert_eq!(file(&a, "y").await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_never_lands_a_change_that_left_the_queue() {
    // Even if nothing told the worker (the entry vanished underneath it), landing checks that
    // every change is still queued at the head that was tested.
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("", runner).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    let y = change(&a, "y", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &x, "normal").await;
    enqueue(&a, &y, "normal").await;
    a.code.start_queues().unwrap();
    wait_queue(&a, "testing", |q| q["state"] == "testing" && q["batch"]["tip"].is_string()).await;
    a.code.db.remove_entry(&id(&x)).unwrap();
    gate.add_permits(100);
    a.wait_change(&id(&y), "landed").await;
    drained(&a).await;
    assert_eq!(&main_log(&a).await[1..], ["y"]);
    assert_eq!(file(&a, "x").await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn main_moving_while_a_batch_is_bisected_retests_everything() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("", runner).await;
    // The whole batch's run, then the base's (asked afresh, green or not), then bisecting.
    let mut ids = Vec::new();
    for i in 0..4 {
        let mut files = json!({ format!("f/{i}"): { "content": "x\n" } });
        if i == 2 {
            files["bad/2"] = json!({ "content": "!\n" });
        }
        let c = change(&a, &format!("change {i}"), files).await;
        enqueue(&a, &c, "normal").await;
        ids.push(id(&c));
    }
    a.code.start_queues().unwrap();
    gate.add_permits(2);
    wait_queue(&a, "bisecting", |q| q["state"] == "bisecting").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "hotfix", "files": { "hot": { "content": "1\n" } }, "bypass": true }))).await;
    gate.add_permits(1000);
    drained(&a).await;
    let culprit = a.ok("GET", &format!("/v1/code/changes/{}", ids[2]), None).await;
    assert_eq!(culprit["queue"]["state"], "ejected", "{culprit}");
    assert_eq!(&main_log(&a).await[1..], ["hotfix", "change 0", "change 1", "change 3"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_repo_stops_its_queue_worker() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    a.ok("POST", &format!("{P}/queue/pause"), None).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    for _ in 0..100 {
        if a.code.queue_workers() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(a.code.queue_workers(), 1);
    let (s, _) = a.req("DELETE", P, None, None).await;
    assert!(s.is_success());
    for _ in 0..500 {
        if a.code.queue_workers() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(a.code.queue_workers(), 0, "the worker stopped");
    assert!(a.code.db.queued_repos().unwrap().is_empty(), "its entries are gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_finishes_a_batch_that_had_landed() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    // Simulate a crash after the ref moved but before the entry was finished: land the change
    // directly and leave its entry `landing` with that changeset.
    let r = a.code.find_repo("acme", "api").unwrap();
    let cs = a.code.store.resolve(&r.id, x["head"].as_str().unwrap()).unwrap().unwrap();
    let landed = a.code.store.land(&r.id, "main", cs).await.unwrap();
    let e = a.code.db.entry_for_change(&id(&x)).unwrap().unwrap();
    a.code.db.set_entry(&e.id, code_control::model::EntryState::Landing, Some("qb_x"), Some(&code_control::cs_id(&landed.changeset))).unwrap();
    // Another `landing` entry whose tip never made it: back in line.
    let y = change(&a, "y", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &y, "normal").await;
    let ey = a.code.db.entry_for_change(&id(&y)).unwrap().unwrap();
    let fake_tip = a.code.store.resolve(&r.id, y["head"].as_str().unwrap()).unwrap().unwrap();
    a.code.db.set_entry(&ey.id, code_control::model::EntryState::Landing, Some("qb_x"), Some(&code_control::cs_id(&fake_tip))).unwrap();

    a.code.start_queues().unwrap();
    let c = a.wait_change(&id(&x), "landed").await;
    assert_eq!(c["landed_as"], code_control::cs_id(&landed.changeset));
    a.wait_change(&id(&y), "landed").await;
    assert_eq!(&main_log(&a).await[1..], ["x", "y"], "x landed once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_pushes_to_main_are_queued() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let base = a.serve().await;
    let url = format!("{base}/git/acme/api.git");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    git(home, home, &["clone", "-q", &url, "w"]);
    let w = home.join("w");
    write(&w, "pushed.txt", "hi\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "pushed by git"]);
    let out = git_raw(home, &w, &["push", "origin", "main"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the ref isn't updated yet: {err}");
    assert!(err.contains("queued as change #1 (position 1)"), "{err}");
    assert!(err.contains("roll code queue acme/api"), "{err}");
    // refs/land/main goes through the queue as well; the same head isn't queued twice.
    let out = git_raw(home, &w, &["push", "origin", "HEAD:refs/land/main"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("queued as change #1"), "{err}");
    let q = queue(&a).await;
    assert_eq!(q["stats"]["depth"], 1);
    assert_eq!(q["entries"][0]["title"], "pushed by git");
    a.code.start_queues().unwrap();
    drained(&a).await;
    assert_eq!(file(&a, "pushed.txt").await.as_deref(), Some("hi\n"));
    git(home, &w, &["pull", "-q", "--rebase", "origin", "main"]);
    // Pushes to other branches are untouched by the queue.
    git(home, &w, &["push", "-q", "origin", "HEAD:feature"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blockers_keep_changes_out_of_the_queue() {
    let a = queue_app("[queue]\nrequire_change_checks = true\n", Arc::new(QueueRunner::default())).await;
    // A draft.
    let c = a.ok("POST", &format!("{P}/changes"), Some(json!({ "title": "wip", "message": "wip", "draft": true, "files": { "w": { "content": "w\n" } } }))).await;
    assert_eq!(c["draft"], true);
    let kinds = |v: &Value| v["blockers"].as_array().unwrap().iter().map(|b| b["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(kinds(&c), ["draft", "checks"]);
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&c)), None, None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(kinds(&v), ["draft", "checks"]);
    assert!(v["error"].as_str().unwrap().contains("draft"));
    let c = a.ok("PATCH", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), Some(json!({ "draft": false, "title": "ready now" }))).await;
    assert_eq!((c["draft"].clone(), c["title"].clone()), (json!(false), json!("ready now")));
    assert_eq!(kinds(&c), ["checks"]);
    assert!(c["blockers"][0]["message"].as_str().unwrap().contains("ci (not run)"));
    a.ok("POST", &format!("/v1/code/changes/{}/checks", id(&c)), Some(json!({ "name": "ci", "status": "success" }))).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["blockers"], json!([]));
    // Its preview's project requires a visual review: pages that differ from main wait for
    // someone to accept them, then it's free.
    let preview = |state: &str, by: Option<&str>| code_control::model::Preview {
        state: code_control::model::PreviewState::Running,
        url: None,
        postgres: None,
        redis: None,
        error: None,
        created_at: 1,
        environment: Some(code_control::model::PreviewEnvironment {
            id: "pv_v".into(),
            slug: "c1-shop".into(),
            state: "ready".into(),
            services: Vec::new(),
            open: false,
            page: None,
            resources: Vec::new(),
            sleeping_usd_month: 0.0,
            active_usd_hour: 0.0,
            dashboard_url: None,
            github: Default::default(),
            head: None,
            schema_changes: None,
            schema_risks: Vec::new(),
            schema_overlaps: Vec::new(),
            release_ms: None,
            release_locks: Vec::new(),
            release_before_ms: None,
            main_on_change: None,
            release_checks: None,
            rehearsal: None,
            screenshot_url: None,
            expires_at: None,
            with: Vec::new(),
            earlier: Vec::new(),
            browser_checks: Vec::new(),
            browser_checks_rule: None,
            browser_checks_read: false,
            open_notes: None,
            visual_change: None,
            page_speed: None,
            page_health: None,
            page_a11y: None,
            page_links: None,
            slower_routes: None,
            new_errors: None,
            replay: None,
            served_secrets: Vec::new(),
            skipped: None,
            base_change: None,
            diff_url: None,
            pages: Vec::new(),
            speed_budget: None,
            regressions: None,
            regressions_accepted_by: None,
            regressions_compared: false,
            base_branch: None,
            visual_review: Some(code_control::model::PreviewVisualReview { state: state.into(), branch: "main".into(), percent: 8.0, by: by.map(Into::into), required: true, head: None, pages: Vec::new(), untaken: 0, reason: None, flows: Vec::new(), engines_missed: Vec::new() }),
            sign_off: None,
            notes: Vec::new(),
            issues: Vec::new(),
        }),
    };
    a.code.report_environment(&id(&c), Some(&preview("changed", None))).unwrap();
    let v = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(kinds(&v), ["visual"]);
    // A flow that failed on its preview where main's didn't says which, and where.
    let mut failed = preview("changed", None);
    failed.environment.as_mut().unwrap().visual_review.as_mut().unwrap().pages =
        vec![code_control::model::PreviewPageReview { path: "flow:checkout.1".into(), percent: 0.0, by: None, unstable: false, failed: Some("step 1: click #add: nothing matched".into()) }];
    a.code.report_environment(&id(&c), Some(&failed)).unwrap();
    let v = a.ok("GET", &format!("/v1/code/changes/{}", id(&c)), None).await;
    assert_eq!(v["blockers"][0]["message"], "its flow checkout failed at step 1, where main's doesn't: fix it, or someone else accepts it on its preview");
    // In another engine only: the engine named.
    failed.environment.as_mut().unwrap().visual_review.as_mut().unwrap().pages[0].path = "flow:checkout.1@webkit".into();
    a.code.report_environment(&id(&c), Some(&failed)).unwrap();
    let v = a.ok("GET", &format!("/v1/code/changes/{}", id(&c)), None).await;
    assert_eq!(v["blockers"][0]["message"], "its flow checkout in WebKit failed at step 1, where main's doesn't: fix it, or someone else accepts it on its preview");
    // Its own author's acceptance doesn't count; someone else's does.
    let author = v["author"].as_str().unwrap().to_string();
    a.code.report_environment(&id(&c), Some(&preview("accepted", Some(&author)))).unwrap();
    let v = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(kinds(&v), ["visual"], "{v}");
    a.code.report_environment(&id(&c), Some(&preview("accepted", Some("someone-else")))).unwrap();
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["blockers"], json!([]));
    // Pushed again: an acceptance of an earlier head doesn't free this one until it's compared.
    let mut pushed = preview("accepted", Some("someone-else"));
    let e = pushed.environment.as_mut().unwrap();
    e.head = c["head"].as_str().map(Into::into);
    e.visual_review.as_mut().unwrap().head = Some("cs_earlier".into());
    a.code.report_environment(&id(&c), Some(&pushed)).unwrap();
    assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["visual"], "accepted at an earlier head");
    pushed.environment.as_mut().unwrap().visual_review.as_mut().unwrap().head = c["head"].as_str().map(Into::into);
    a.code.report_environment(&id(&c), Some(&pushed)).unwrap();
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await["blockers"], json!([]), "accepted at its head");
    a.code.report_environment(&id(&c), Some(&preview("accepted", Some("someone-else")))).unwrap();
    // Required regressions against main's preview wait the same way: its author's acceptance
    // doesn't count, someone else's does.
    let regressed = |by: Option<&str>| {
        let mut p = preview("accepted", Some("someone-else"));
        let e = p.environment.as_mut().unwrap();
        e.regressions = Some("required".into());
        e.regressions_compared = by != Some("not compared");
        e.new_errors = Some(code_control::model::PreviewNewErrors { branch: "main".into(), total: 1, errors: Vec::new() });
        e.regressions_accepted_by = by.map(Into::into);
        p
    };
    a.code.report_environment(&id(&c), Some(&regressed(None))).unwrap();
    assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["regressions"]);
    // Not compared at its head isn't clean: it waits too.
    a.code.report_environment(&id(&c), Some(&regressed(Some("not compared")))).unwrap();
    assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["regressions"]);
    a.code.report_environment(&id(&c), Some(&regressed(Some(&author)))).unwrap();
    assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["regressions"]);
    a.code.report_environment(&id(&c), Some(&regressed(Some("someone-else")))).unwrap();
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["blockers"], json!([]));
    // A required sign-off waits for everyone its preview asked, at its head: one still to come,
    // one given at an earlier head, nobody asked yet and its own author's all hold it.
    let head = c["head"].as_str().unwrap().to_string();
    let signed = |state: &str, signed: &[&str], waiting: &[&str], at: &str| {
        let mut p = regressed(Some("someone-else"));
        let names = |all: &[&str]| all.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        p.environment.as_mut().unwrap().sign_off = Some(code_control::model::PreviewSignOff { state: state.into(), required: true, head: at.into(), signed: names(signed), waiting: names(waiting) });
        p
    };
    for (p, why) in [
        (signed("waiting", &["ada"], &["bob"], &head), "its preview waits for a sign-off from bob"),
        (signed("signed", &["ada", "bob"], &[], "cs_earlier"), "nobody has been asked to sign off on its preview at its head yet"),
        (signed("pending", &[], &[], &head), "nobody has been asked to sign off on its preview at its head yet (they're asked once it's up)"),
        (signed("signed", &["ada", &author], &[], &head), "its preview was signed off by its own author: someone else must sign off"),
    ] {
        a.code.report_environment(&id(&c), Some(&p)).unwrap();
        let v = a.ok("GET", &format!("/v1/code/changes/{}", id(&c)), None).await;
        assert_eq!((kinds(&v), v["blockers"][0]["message"].as_str()), (vec!["sign_off".to_string()], Some(why)));
    }
    a.code.report_environment(&id(&c), Some(&signed("signed", &["ada", "bob"], &[], &head))).unwrap();
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{}", id(&c)), None).await["blockers"], json!([]), "everyone asked signed off at its head");
    // Required browser checks (production's, on its preview's head) wait while one fails or runs.
    let checked = |state: &str| {
        let mut p = regressed(Some("someone-else"));
        let e = p.environment.as_mut().unwrap();
        e.browser_checks_rule = Some("required".into());
        e.browser_checks = vec![code_control::model::PreviewBrowserCheck { service: "web".into(), name: "checkout".into(), state: state.into() }];
        e.browser_checks_read = true;
        p
    };
    for state in ["failed", "pending"] {
        a.code.report_environment(&id(&c), Some(&checked(state))).unwrap();
        assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["browser"], "{state}");
    }
    // A new head has none until they're read there: that isn't production having none.
    let mut unread = checked("passed");
    let e = unread.environment.as_mut().unwrap();
    (e.browser_checks, e.browser_checks_read) = (Vec::new(), false);
    a.code.report_environment(&id(&c), Some(&unread)).unwrap();
    assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["browser"], "not read at its head yet");
    unread.environment.as_mut().unwrap().browser_checks_read = true;
    a.code.report_environment(&id(&c), Some(&unread)).unwrap();
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await["blockers"], json!([]), "read, and production has none");
    a.code.report_environment(&id(&c), Some(&checked("passed"))).unwrap();
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["blockers"], json!([]));
    // A required release check waits for the rehearsal at its head, then on main's code on its
    // migrated data.
    let released = |ok: Option<bool>, broke: bool| {
        let mut p = checked("passed");
        let e = p.environment.as_mut().unwrap();
        e.release_checks = Some("required".into());
        e.rehearsal = Some(code_control::model::PreviewRehearsal { ok, error: None });
        e.main_on_change = Some(code_control::model::PreviewMainOnChange { asked: 2, broke: if broke { vec![("/orders".into(), 500, 200)] } else { Vec::new() } });
        p
    };
    for (ok, broke) in [(None, false), (Some(false), false), (Some(true), true)] {
        a.code.report_environment(&id(&c), Some(&released(ok, broke))).unwrap();
        assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["release"], "{ok:?} {broke}");
    }
    // Not settled at its head yet (main's code on its data runs before it settles): it waits.
    let mut converging = released(Some(true), false);
    converging.environment.as_mut().unwrap().state = "updating".into();
    a.code.report_environment(&id(&c), Some(&converging)).unwrap();
    assert_eq!(kinds(&a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await), ["release"], "still converging");
    a.code.report_environment(&id(&c), Some(&released(Some(true), false))).unwrap();
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["blockers"], json!([]));
    enqueue(&a, &c, "normal").await;
    // Marking a queued change draft takes it out.
    let c = a.ok("PATCH", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), Some(json!({ "draft": true }))).await;
    assert_eq!(c["state"], "open");
    assert_eq!(queue(&a).await["stats"]["depth"], 0);
    let (s, _) = a.req("PATCH", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), Some(json!({ "draft": "yes" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // An untrusted change (a fork's pull request) needs a writer to approve its head.
    let r = a.code.find_repo("acme", "api").unwrap();
    let u = a
        .code
        .create_change_as(&r, &Caller::Admin, &json!({ "title": "from a fork", "message": "fork", "files": { "f": { "content": "f\n" } } }), None, false)
        .await
        .unwrap();
    let u = a.ok("GET", &format!("/v1/code/changes/{}", u.id), None).await;
    assert_eq!(u["trusted"], false);
    assert!(kinds(&u).contains(&"untrusted".to_string()));
    let u = a.ok("POST", &format!("/v1/code/changes/{}/approve-run", id(&u)), None).await;
    assert_eq!(u["run_approved"], true);
    assert!(!kinds(&u).contains(&"untrusted".to_string()));
    // Queued, it's still the fork's words (MCP's lockdown withholds its title and output).
    a.ok("POST", &format!("/v1/code/changes/{}/checks", id(&u)), Some(json!({ "name": "ci", "status": "success" }))).await;
    a.ok("POST", &format!("/v1/code/changes/{}/enqueue", id(&u)), None).await;
    let q = queue(&a).await;
    let entry = q["entries"].as_array().into_iter().flatten().chain(q["recent"].as_array().into_iter().flatten()).find(|e| e["change"] == u["id"]).cloned();
    assert_eq!(entry.as_ref().map(|e| e["outside"].clone()), Some(json!(true)), "{q}");
    a.req("DELETE", &format!("/v1/code/changes/{}/enqueue", id(&u)), None, None).await;
    // A new revision needs approving again.
    let u = a.ok("POST", &format!("/v1/code/changes/{}/revise", id(&u)), Some(json!({ "message": "fork v2", "files": { "f": { "content": "f2\n" } } }))).await;
    assert_eq!(u["run_approved"], false);
    assert!(kinds(&u).contains(&"untrusted".to_string()));
    let audit = a.ok("GET", &format!("{P}/audit"), None).await;
    assert_eq!(audit[0]["action"], "approve_run");

    // Landed and closed changes can't be queued.
    let x = change(&a, "closed", json!({ "z": { "content": "z\n" } })).await;
    a.ok("POST", &format!("/v1/code/changes/{}/close", id(&x)), None).await;
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&x)), None, None).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

/// roll secrets for acme/api: STRIPE_KEY in production holds `sk_live_51Hx9Q2`.
struct FakeSecrets;

#[async_trait]
impl code_control::SecretEnv for FakeSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("not in this test")
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, repo: &str, candidates: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        let hit = candidates.iter().position(|c| c == "sk_live_51Hx9Q2").filter(|_| repo == "acme/api");
        Ok(hit.map(|index| code_control::FoundLeak { index, key: "STRIPE_KEY".into(), environment: "production".into(), folder: "/".into(), rotatable: false }).into_iter().collect())
    }
    /// Only STRIPE_KEY is set (in production).
    async fn missing(&self, _: &str, keys: Vec<String>) -> anyhow::Result<Vec<(String, Vec<String>)>> {
        Ok(keys.into_iter().filter(|k| k != "STRIPE_KEY").map(|k| (k, vec!["production".to_string()])).collect())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_that_adds_a_secrets_value_is_blocked_until_it_is_removed() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    a.code.set_secret_env(Arc::new(FakeSecrets));
    let c = change(&a, "config", json!({ "config.js": { "content": "export const port = 8080;\nconst stripe = \"sk_live_51Hx9Q2\";\n" } })).await;
    let leak = |v: &Value| v["blockers"].as_array().unwrap().iter().find(|b| b["kind"] == "secret_leak").cloned();
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(leak(&c).unwrap()["message"], "adds the value of STRIPE_KEY (production): rotate it and remove it from the change");
    assert_eq!((leak(&c).unwrap()["key"].clone(), leak(&c).unwrap()["environments"].clone()), (json!("STRIPE_KEY"), json!(["production"])), "where to fix it");
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&c)), None, None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(leak(&v).is_some() && !v.to_string().contains("sk_live_51Hx9Q2"), "{v}");
    let c = a.ok("POST", &format!("/v1/code/changes/{}/revise", id(&c)), Some(json!({ "message": "config", "files": { "config.js": { "content": "const stripe = process.env.STRIPE_KEY;\nconst dsn = process.env.SENTRY_DSN;\n" } } }))).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(leak(&c), None);
    // A variable it starts reading that an environment lacks: a notice, never a blocker. Not on a
    // public repo, where anyone could guess names in a diff to learn what roll secrets holds.
    assert_eq!(c["notices"], Value::Null);
    a.ok("PATCH", P, Some(json!({ "visibility": "private" }))).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["notices"], json!([{ "kind": "secret_missing", "message": "reads SENTRY_DSN, which isn't set in every roll secrets environment", "key": "SENTRY_DSN" }]));
    assert!(!c["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == "secret_missing"));

    // A value that landed before (here, before roll secrets was on): a scan says where, not what.
    let b = app(None);
    b.repo("acme", "api").await;
    b.ok("POST", &format!("{P}/land"), Some(json!({ "message": "old", "files": { "src/pay.js": { "content": "// payments\nconst key = 'sk_live_51Hx9Q2';\n" }, "README.md": { "content": "# api\n" } } }))).await;
    b.code.set_secret_env(Arc::new(FakeSecrets));
    let scan = b.ok("GET", &format!("{P}/leaks"), None).await;
    assert_eq!((scan["files"].as_u64(), &scan["found"]), (Some(2), &json!([{ "key": "STRIPE_KEY", "environment": "production", "folder": "/", "path": "src/pay.js", "line": 2 }])));
    assert!(!scan.to_string().contains("sk_live"));
    // Removed since: gone from the head, still in history, so it's still out.
    let fixed = b.ok("POST", &format!("{P}/land"), Some(json!({ "message": "use the env", "files": { "src/pay.js": { "content": "const key = process.env.STRIPE_KEY;\n" } } }))).await;
    assert!(fixed["changeset"].is_string(), "{fixed}");
    let scan = b.ok("GET", &format!("{P}/leaks?history=10"), None).await;
    assert_eq!((scan["found"].as_array().unwrap().len(), scan["commits"].as_u64()), (0, Some(2)));
    assert_eq!((scan["history"][0]["key"].as_str(), scan["history"][0]["path"].as_str(), scan["history"].as_array().unwrap().len()), (Some("STRIPE_KEY"), Some("src/pay.js"), 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_credential_roll_secrets_doesnt_hold_is_a_notice_or_by_roll_toml_a_blocker() {
    // Built from pieces: push protection scans this repo. Obviously a fixture, still the shape.
    let aws = ["AKIA", "ROLLFIXTURE", "23456"].concat();
    let placeholder = ["sk_", "live_", &"x".repeat(24)].concat();
    let files = json!({ "deploy.py": { "content": format!("import os\naws_access_key_id = \"{aws}\"\nstripe = \"{placeholder}\"\n") } });
    let unstored = |v: &Value, field: &str| v[field].as_array().into_iter().flatten().filter(|b| b["kind"] == "secret_unstored").cloned().collect::<Vec<_>>();

    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    a.code.set_secret_env(Arc::new(FakeSecrets));
    let c = change(&a, "deploy", files.clone()).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    // A notice by default, naming kind, file and line; the placeholder isn't one.
    let found = unstored(&c, "notices");
    assert_eq!(found.len(), 1, "{c}");
    assert_eq!(found[0]["message"], "adds what looks like an AWS access key at deploy.py:2, which roll secrets doesn't hold: store it as AWS_ACCESS_KEY_ID (roll secrets scan --store AWS_ACCESS_KEY_ID=deploy.py:2) and read it with os.environ[\"AWS_ACCESS_KEY_ID\"], or allow it in .roll/secrets-allow");
    assert_eq!((found[0]["path"].as_str(), found[0]["line"].as_u64()), (Some("deploy.py"), Some(2)));
    assert!(unstored(&c, "blockers").is_empty() && !c.to_string().contains(&aws), "{c}");
    // The default branch's allow-list keeps it, by path or by fingerprint.
    let fp = found[0]["fingerprint"].as_str().unwrap().to_string();
    for allow in ["# fixtures\ndeploy.*\n".to_string(), format!("{fp}\n")] {
        a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "allow", "files": { ".roll/secrets-allow": { "content": allow } }, "bypass": true }))).await;
        let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
        assert!(unstored(&c, "notices").is_empty(), "{allow}: {c}");
    }

    // A repo whose roll.toml blocks them: the change can't be queued, even while roll secrets
    // can't say what it holds (every credential counts as unstored until it can).
    let b = queue_app("[secrets]\nunstored_credentials = \"block\"\n", Arc::new(QueueRunner::default())).await;
    b.code.set_secret_env(Arc::new(DownSecrets));
    let c = change(&b, "deploy", files).await;
    let (s, v) = b.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&c)), None, None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(unstored(&v, "blockers").len() == 1 && !v.to_string().contains(&aws), "{v}");
}

/// roll secrets holding nothing, with validity checks on: the live fixture GitHub token works
/// (login roll-fixture), an AWS key's account is read from its id without trying it, anything else
/// is refused. Keeps what it was asked about.
#[derive(Default)]
struct CheckingSecrets(std::sync::Mutex<Vec<(String, Option<String>)>>);

#[async_trait]
impl code_control::SecretEnv for CheckingSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("not in this test")
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
    async fn validity(&self, _: &str, found: Vec<(String, Option<String>)>) -> anyhow::Result<Vec<code_control::model::CredentialValidity>> {
        self.0.lock().unwrap().extend(found.iter().cloned());
        Ok(found
            .into_iter()
            .map(|(value, _)| {
                let live = value.contains("RollFixtureLive");
                let aws = roll_auth::credentials::aws_account(&value);
                code_control::model::CredentialValidity {
                    fingerprint: roll_auth::credentials::fingerprint(&value),
                    result: if live { "live" } else if aws.is_some() { "unknown" } else { "invalid" }.into(),
                    account: if live { Some("roll-fixture".into()) } else { aws },
                    checked_at: Some(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64),
                    rotator: live.then(|| "github-app".into()),
                }
            })
            .collect())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_credential_that_still_works_ranks_first_and_says_live() {
    // Built from pieces: push protection scans this repo.
    let (aws, secret) = (["AKIA", "ROLLFIXTURE", "23456"].concat(), ["rollFixture", "SecretKey", "0123456789", "abcdefghij"].concat());
    let (dead, live) = (["ghp_", "RollFixtureDeadToken", "0123456789abcdef"].concat(), ["ghp_", "RollFixtureLiveToken", "0123456789abcdef"].concat());
    let account = roll_auth::credentials::aws_account(&aws).unwrap();
    let files = json!({ "deploy.py": { "content": format!("old = \"{dead}\"\naws_access_key_id = \"{aws}\"\naws_secret_access_key = \"{secret}\"\ntoken = \"{live}\"\n") } });
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let checking = Arc::new(CheckingSecrets::default());
    a.code.set_secret_env(checking.clone());
    let c = change(&a, "deploy", files).await;
    // The check runs in the background: the notices say what it found once it answered.
    let mut notices = Value::Null;
    for _ in 0..100 {
        let v = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
        notices = v["notices"].clone();
        if notices.as_array().is_some_and(|n| n.iter().filter(|b| b["validity"].is_object()).count() == 3) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(notices[0]["message"], "adds what looks like a GitHub token at deploy.py:4 (live: its provider accepted it, account roll-fixture), which roll secrets doesn't hold: rotate it, then store it as GITHUB_TOKEN (roll secrets scan --store GITHUB_TOKEN=deploy.py:4) and read it with os.environ[\"GITHUB_TOKEN\"], or allow it in .roll/secrets-allow", "{notices}");
    assert_eq!((notices[0]["validity"]["result"].as_str(), notices[0]["validity"]["rotator"].as_str()), (Some("live"), Some("github-app")));
    assert!(notices[1]["message"].as_str().unwrap().starts_with("adds what looks like a GitHub token at deploy.py:1 (revoked or invalid, its provider said)"), "{notices}");
    assert!(notices[2]["message"].as_str().unwrap().starts_with(&format!("adds what looks like an AWS access key at deploy.py:2 (account {account}, not tried)")), "{notices}");
    // The key id went with the secret next to it, and no value is in what the change shows.
    assert!(checking.0.lock().unwrap().contains(&(aws.clone(), Some(secret.clone()))));
    assert!(![&aws, &secret, &dead, &live].iter().any(|v| notices.to_string().contains(v.as_str())));

    // Where roll.toml blocks them, one its provider refused doesn't block (still a notice): the
    // change lands. Until the check answers, it blocks.
    let b = queue_app("[secrets]\nunstored_credentials = \"block\"\n", Arc::new(QueueRunner::default())).await;
    b.code.set_secret_env(Arc::new(CheckingSecrets::default()));
    let c = change(&b, "old", json!({ "old.py": { "content": format!("old = \"{dead}\"\n") } })).await;
    let mut v = Value::Null;
    for _ in 0..100 {
        v = b.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
        if v["notices"].as_array().is_some_and(|n| n.iter().any(|b| b["validity"]["result"] == "invalid")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!v["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == "secret_unstored"), "{v}");
    let (s, v) = b.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&c)), None, None).await;
    assert!(s.is_success(), "{s} {v}");
}

/// roll secrets that can't answer: every lookup fails.
struct DownSecrets;

#[async_trait]
impl code_control::SecretEnv for DownSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("roll secrets is down")
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("roll secrets is down")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        anyhow::bail!("roll secrets is down")
    }
}

/// roll secrets in process, wired as rolld's `ForCode` wires it: the projects that have the repo on
/// their canvas and count for it, and the request's own grant (or the operator) deciding.
struct InProcessSecrets(Arc<roll_secrets::Secrets>, Arc<roll_workspace::Workspace>);

fn secrets_error(e: roll_secrets::Error) -> code_control::Error {
    use roll_secrets::Error as E;
    match e {
        E::BadRequest(m) => code_control::Error::Invalid(m),
        E::Forbidden(m) => code_control::Error::Forbidden(m),
        E::NotFound(m) => code_control::Error::NotFound(m),
        E::Conflict("no_project", m) => code_control::Error::Unprocessable(m),
        E::Conflict(_, m) => code_control::Error::Conflict(m),
        e => code_control::Error::Internal(anyhow::anyhow!(e.to_string())),
    }
}

#[async_trait]
impl code_control::SecretEnv for InProcessSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("not in this test")
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, repo: &str, candidates: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        let mut out = Vec::new();
        for p in self.1.projects_of("repo", repo)?.into_iter().filter(|p| self.0.counts_for_repo(p, repo)) {
            out.extend(self.0.leak_matches(&p, &candidates)?.into_iter().map(|(index, l)| code_control::FoundLeak { index, key: l.key, environment: l.environment, folder: l.path, rotatable: false }));
        }
        Ok(out)
    }
    async fn store_target(&self, repo: &str, asker: &code_control::SecretsAsker, prefer: Option<&str>) -> code_control::Result<code_control::StoreTarget> {
        let caller = self.0.caller_of(asker.operator, asker.user.as_ref(), asker.grant.as_ref()).map_err(secrets_error)?;
        let t = self.0.found_target(repo, prefer, &caller).map_err(secrets_error)?;
        Ok(code_control::StoreTarget { project: t.project, project_name: t.project_name, environments: t.environments, environment: t.environment })
    }
    async fn store(&self, repo: &str, asker: &code_control::SecretsAsker, c: code_control::StoreCredential) -> code_control::Result<code_control::StoredCredential> {
        let caller = self.0.caller_of(asker.operator, asker.user.as_ref(), asker.grant.as_ref()).map_err(secrets_error)?;
        let s = self.0.store_found(repo, c.environment.as_deref(), c.prefer.as_deref(), &c.path, &c.key, c.value.0, c.message, &caller).map_err(secrets_error)?;
        Ok(code_control::StoredCredential { project: s.project, environment: s.environment, path: s.path, change: s.change, request: s.request })
    }
}

/// roll secrets (open, as a loopback rolld is) and a project `shop` owned by `owner` ("": the
/// operator's, which counts for its canvas) with acme/api on its canvas.
fn in_process_secrets(dir: &Path, owner: &str) -> (Arc<roll_secrets::Secrets>, String, InProcessSecrets) {
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create(owner, "shop", "", None).unwrap().id;
    ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Repo, "acme/api", 0.0, 0.0).unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("secrets.db")), "secrets").unwrap();
    let opts = roll_secrets::Options {
        keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
        key_source: roll_secrets::KeySource::Env,
        links: Default::default(),
        syncs: Default::default(),
        open: true,
        trust_forwarded_for: false,
        web_url: None,
        deliver: None,
        grants: None,
        people: None,
        kms: None,
        sts: None,
        outside: None,
        directory: None,
        github: None,
        clouds: None,
        workloads: None,
        gateways: None,
    };
    let secrets = Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap());
    (secrets.clone(), project, InProcessSecrets(secrets, ws))
}

/// A change that adds an AWS key at deploy.py:2, and its `secret_unstored` notice's fingerprint.
async fn unstored_change(a: &App, aws: &str) -> (String, String) {
    let c = change(a, "deploy", json!({ "deploy.py": { "content": format!("import os\naws_access_key_id = \"{aws}\"\n") } })).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    let n = c["notices"].as_array().into_iter().flatten().find(|n| n["kind"] == "secret_unstored").unwrap_or_else(|| panic!("{c}"));
    (id(&c), n["fingerprint"].as_str().unwrap().to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_stores_a_notices_credential_in_the_project_the_repo_is_trusted_for() {
    // Built from pieces: push protection scans this repo.
    let aws = ["AKIA", "ROLLFIXTURE", "23456"].concat();
    let dir = tempfile::tempdir().unwrap();
    // roll.toml's checks read staging:/api: that's where it's suggested.
    let a = queue_app("secrets = \"staging:/api\"\n", Arc::new(QueueRunner::default())).await;
    let (secrets, project, env) = in_process_secrets(dir.path(), "");
    a.code.set_secret_env(Arc::new(env));
    let (cid, fp) = unstored_change(&a, &aws).await;
    let at = format!("/v1/code/changes/{cid}/unstored/{fp}");

    let target = a.ok("GET", &at, None).await;
    assert_eq!((&target["project"]["id"], &target["environment"], &target["path"], &target["key"]), (&json!(project), &json!("staging"), &json!("/api"), &json!("AWS_ACCESS_KEY_ID")), "{target}");
    assert_eq!(target["environments"], json!(["development", "staging", "production"]));
    let stored = a.ok("POST", &format!("{at}/store"), Some(json!({}))).await;
    assert_eq!(
        stored,
        json!({ "key": "AWS_ACCESS_KEY_ID", "project": project, "environment": "staging", "path": "/api", "file": "deploy.py", "line": 2, "replacement": "os.environ[\"AWS_ACCESS_KEY_ID\"]", "change": 1, "request": null })
    );
    let held = secrets.values(&project, "staging", "/api", true, None, &roll_secrets::Caller::operator()).unwrap();
    assert_eq!(held.values.get("AWS_ACCESS_KEY_ID").map(|v| v.expose().to_string()), Some(aws.clone()));
    // Another key and environment as asked; a key already there is refused, never overwritten.
    let other = a.ok("POST", &format!("{at}/store"), Some(json!({ "key": "DEPLOY_AWS_KEY", "environment": "development", "path": "/" }))).await;
    assert_eq!((&other["environment"], &other["replacement"]), (&json!("development"), &json!("os.environ[\"DEPLOY_AWS_KEY\"]")));
    let (s, v) = a.req("POST", &format!("{at}/store"), Some(json!({})), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    // Neither the answers nor roll code's audit log hold the value.
    let audit = a.ok("GET", &format!("{P}/audit"), None).await;
    assert_eq!(audit[0]["action"], "secret_unstored_stored");
    for v in [&target, &stored, &other, &v, &audit] {
        assert!(!v.to_string().contains(&aws), "{v}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn storing_a_notices_credential_needs_write_in_the_folder_and_a_trusted_project() {
    use axum::body::Body;
    use tower::ServiceExt;
    let aws = ["AKIA", "ROLLFIXTURE", "65432"].concat();
    let dir = tempfile::tempdir().unwrap();
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let (secrets, project, env) = in_process_secrets(dir.path(), "");
    a.code.set_secret_env(Arc::new(env));
    let (cid, fp) = unstored_change(&a, &aws).await;
    // A roll token that may read the project's secrets but write none: roll secrets refuses it.
    let rule = roll_auth::scope::Rule {
        product: "secrets".into(),
        resources: roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::Project { project: project.clone() }]),
        environments: None,
        paths: None,
        unprotected: false,
        keys: None,
        hours: None,
        quota: None,
        within: None,
        actions: std::collections::BTreeMap::from([(roll_auth::scope::Action::Read, roll_auth::scope::Effect::Allow)]),
    };
    let grant = roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: "tok_reader".into(), name: "reader".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(roll_auth::scope::Scope(vec![rule])) };
    let mut req = axum::http::Request::post(format!("/v1/code/changes/{cid}/unstored/{fp}/store")).header("content-type", "application/json").body(Body::from("{}")).unwrap();
    req.extensions_mut().insert(grant);
    let resp = a.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(secrets.values(&project, "development", "/", true, None, &roll_secrets::Caller::operator()).unwrap().values.is_empty());

    // A person's project with acme/api on its canvas doesn't stand for it: no project to store in.
    let b = queue_app("", Arc::new(QueueRunner::default())).await;
    let dir = tempfile::tempdir().unwrap();
    let (_, _, env) = in_process_secrets(dir.path(), "usr_mallory");
    b.code.set_secret_env(Arc::new(env));
    let (cid, fp) = unstored_change(&b, &aws).await;
    let (s, v) = b.req("POST", &format!("/v1/code/changes/{cid}/unstored/{fp}/store"), Some(json!({})), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(!v.to_string().contains(&aws), "{v}");

    // An outsider's change (a fork's pull request) carries their credential, not the repo's: it's
    // never stored in the trusted project, even once a writer approves its run.
    let r = a.code.find_repo("acme", "api").unwrap();
    let fork = json!({ "title": "from a fork", "message": "fork", "files": { "settings.py": { "content": format!("aws_access_key_id = \"{aws}\"\n") } } });
    let u = a.code.create_change_as(&r, &Caller::Admin, &fork, None, false).await.unwrap();
    a.ok("POST", &format!("/v1/code/changes/{}/approve-run", u.id), None).await;
    let u = a.ok("GET", &format!("/v1/code/changes/{}", u.id), None).await;
    let n = u["notices"].as_array().into_iter().flatten().find(|n| n["kind"] == "secret_unstored").unwrap_or_else(|| panic!("{u}"));
    let at = format!("/v1/code/changes/{}/unstored/{}", id(&u), n["fingerprint"].as_str().unwrap());
    for (method, path) in [("GET", at.clone()), ("POST", format!("{at}/store"))] {
        let (s, v) = a.req(method, &path, if method == "POST" { Some(json!({})) } else { None }, None).await;
        assert_eq!(s, StatusCode::CONFLICT, "{method} {v}");
    }
    assert!(secrets.values(&project, "development", "/", true, None, &roll_secrets::Caller::operator()).unwrap().values.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revert_restores_the_parent_and_keeps_later_work() {
    let a = app(None);
    a.repo("acme", "api").await;
    let init = a
        .ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": {
            "keep.txt": { "content": "1\n2\n3\n4\n5\n6\n7\n8\n" },
            "gone.txt": { "content": "deleted by the culprit\n" },
            "run.sh": { "content": "#!/bin/sh\n", "mode": "100755" },
            "dir/a": { "content": "a\n" },
        } })))
        .await;
    let culprit = a
        .ok("POST", &format!("{P}/land"), Some(json!({ "base": init["changeset"], "message": "the culprit", "files": {
            "keep.txt": { "content": "1\nBROKEN\n3\n4\n5\n6\n7\n8\n" },
            "gone.txt": { "delete": true },
            "new.txt": { "content": "added by the culprit\n" },
            "run.sh": { "content": "#!/bin/sh\n", "mode": "100644" },
            "dir/a": { "delete": true },
        } })))
        .await;
    // Later work on the same file, elsewhere in it.
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "later", "files": { "keep.txt": { "content": "1\nBROKEN\n3\n4\n5\n6\n7\nlater\n" } } }))).await;

    let r = a.code.find_repo("acme", "api").unwrap();
    let cs = a.code.store.resolve(&r.id, culprit["changeset"].as_str().unwrap()).unwrap().unwrap();
    let w = a.code.create_work(&r, &json!({ "title": "main broken", "labels": ["broken-main"], "priority": 0 })).unwrap();
    // As a suggestion, the item keeps its state (it never passes through review).
    let suggested = a.code.revert(&r, &cs, Some(&w.id), "It broke ci.", true).await.unwrap();
    assert_eq!(a.code.work_or_404(&w.id).unwrap().state.as_str(), "open");
    a.code.close_change(&suggested, None).unwrap();
    let revert = a.code.revert(&r, &cs, Some(&w.id), "It broke ci.", false).await.unwrap();
    assert_eq!(a.code.work_or_404(&w.id).unwrap().state.as_str(), "review", "a revert that will land starts the work");
    assert_eq!(revert.title, "Revert: the culprit");
    assert_eq!(revert.author, "roll");
    assert_eq!(revert.work_item.as_deref(), Some(w.id.as_str()));
    assert!(revert.body.contains("It broke ci."));
    let v = a.code.land_revert(&r, &revert).await.unwrap();
    assert_eq!(v["status"], "landed", "{v}");
    assert_eq!(file(&a, "keep.txt").await.as_deref(), Some("1\n2\n3\n4\n5\n6\n7\nlater\n"), "the culprit's line is undone, later work kept");
    assert_eq!(file(&a, "gone.txt").await.as_deref(), Some("deleted by the culprit\n"));
    assert_eq!(file(&a, "new.txt").await, None);
    assert_eq!(file(&a, "dir/a").await.as_deref(), Some("a\n"));
    let tree = a.ok("GET", &format!("{P}/tree/main"), None).await;
    let run = tree["entries"].as_array().unwrap().iter().find(|e| e["name"] == "run.sh").unwrap().clone();
    assert_eq!(run["mode"], "100755", "the mode comes back too");
    let item = a.ok("GET", &format!("/v1/code/work/{}", w.id), None).await;
    assert_eq!(item["state"], "done", "landing the revert finishes the broken-main item");
    // The first changeset can't be reverted.
    let first = a.code.store.resolve(&r.id, init["changeset"].as_str().unwrap()).unwrap().unwrap();
    assert!(a.code.revert(&r, &first, None, "", false).await.is_err());
}

/// A push sent again: what the first did is done once, and what it hadn't come to is done now. A pushed branch opens its
/// change, a commit that landed rebased lands no second time, and the change it's opened as can be reverted, and opened and landed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_sent_again_finishes_what_the_first_began() {
    use code_git::{GitBackend, ObjectId, ReceiveRequest, RefUpdate};
    let a = app(None);
    a.repo("acme", "api").await;
    let init = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "a.txt": { "content": "a\n" } } }))).await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "other", "files": { "b.txt": { "content": "b\n" } } }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let root = a.code.store.resolve(&r.id, init["changeset"].as_str().unwrap()).unwrap().unwrap();
    let edit = |to: &str| (code_store::RepoPath::new("a.txt").unwrap(), code_store::Edit::Write { content: to.to_string().into(), mode: code_store::Mode::Regular });
    let made = async |message: &str, to: &str| {
        let author = code_store::Signature::new("Ana", "ana@roll.sh", 1_760_000_000, 0);
        let new = code_store::NewChangeset { base: Some(root), other_parents: vec![], author, committer: None, message: message.to_string(), edits: vec![edit(to)] };
        a.code.store.create_changeset(&r.id, new).await.unwrap()
    };
    let git = code_control::git::GitAdapter::new(a.code.clone());
    let oid = |cs: &code_store::ChangesetId| ObjectId(a.code.store.derive_git(&r.id, cs).unwrap().0.0);
    let push = async |name: &str, old: Option<ObjectId>, new: ObjectId| {
        let updates = vec![RefUpdate { name: name.into(), old: old.unwrap_or(ObjectId([0; 20])), new }];
        let out = git.receive("acme/api", ReceiveRequest { updates, objects: vec![], atomic: false, options: vec![], pusher: None, credentials: None }).await.unwrap();
        assert!(out.refs[0].result.is_ok(), "{:?}", out.refs[0].result);
        out.messages.join("\n")
    };
    let changes = async || a.ok("GET", &format!("{P}/changes"), None).await.as_array().unwrap().clone();

    // The branch is there, its change isn't yet.
    let feature = made("feature", "feature\n").await;
    a.code.store.update_ref(&r.id, "refs/heads/feature", code_store::Expect::Absent, Some(feature)).await.unwrap();
    for _ in 0..2 {
        push("refs/heads/feature", None, oid(&feature)).await;
        assert_eq!(changes().await.len(), 1);
    }

    // By a client that knows of the branch's first landing only.
    let fix = made("fix", "fixed\n").await;
    let first = push("refs/heads/main", Some(oid(&root)), oid(&fix)).await;
    let again = push("refs/heads/main", Some(oid(&root)), oid(&fix)).await;
    assert!(first.contains("landed 1 commit as") && again.starts_with(&first) && again.contains("landed before"), "{first}\n{again}");
    let log = async || a.ok("GET", &format!("{P}/log"), None).await["items"].as_array().unwrap().iter().filter(|i| i["message"] == "fix").count();
    assert_eq!(log().await, 1);

    // Opened as a change too, it has landed already, and its button takes it back.
    let landed = async || {
        let c = a.ok("POST", &format!("{P}/changes"), Some(json!({ "title": "fix", "changeset": code_control::cs_id(&fix) }))).await;
        let v = a.ok("POST", &format!("/v1/code/changes/{}/land", c["id"].as_str().unwrap()), Some(json!({}))).await;
        assert_eq!(v["status"], "landed", "{v}");
        c["id"].as_str().unwrap().to_string()
    };
    let id = landed().await;
    assert_eq!(log().await, 1);
    let revert = a.ok("POST", &format!("/v1/code/changes/{id}/revert"), None).await;
    a.ok("POST", &format!("/v1/code/changes/{}/land", revert["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(file(&a, "a.txt").await.as_deref(), Some("a\n"));
    // Opened again from the same commit, it's meant.
    landed().await;
    assert_eq!(file(&a, "a.txt").await.as_deref(), Some("fixed\n"));
}

/// `POST /land` with an `Idempotency-Key`.
async fn land_as(a: &App, key: &str, body: &Value, token: Option<&str>) -> (StatusCode, Value) {
    let mut b = axum::http::Request::builder().method("POST").uri(format!("{P}/land")).header("content-type", "application/json").header("idempotency-key", key);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let r = a.send(b.body(axum::body::Body::from(body.to_string())).unwrap()).await;
    let s = r.status();
    (s, serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap_or(Value::Null))
}

/// A landing with a name is the same one each time it's sent: at once, after others landed, after its lines changed and after a revert.
/// The name is its caller's, for one request; and without one, every request is a landing of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landing_with_a_name_lands_once() {
    let a = app(Some("root"));
    let root = Some("root");
    a.code.create_user_owner("acme", "Acme").unwrap().unwrap();
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "api" })), root).await;
    let acme = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "laptop" })), root).await.1["token"].as_str().unwrap().to_string();
    let land = async |body: Value| {
        let (s, v) = a.req("POST", &format!("{P}/land"), Some(body), root).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v
    };
    let times = async |message: &str| {
        let log = a.req("GET", &format!("{P}/log?limit=100"), None, root).await.1;
        log["items"].as_array().unwrap().iter().filter(|i| i["message"] == message).count()
    };
    let text = |v: &str| (0..20).map(|i| if i == 3 { format!("{v}\n") } else { format!("line {i}\n") }).collect::<String>();
    let init = land(json!({ "message": "init", "files": { "a.txt": { "content": text("a") } } })).await;
    let of = |v: &Value| (v["status"].clone(), v["changeset"].clone(), v["git_commit"].clone());

    // Without a base, and the second while the first is under way.
    let body = json!({ "message": "one", "files": { "one.txt": { "content": "1\n" }, "a.txt": { "content": text("one") } } });
    let ((s, first), (s2, second)) = tokio::join!(land_as(&a, "k1", &body, root), land_as(&a, "k1", &body, root));
    assert_eq!((s, s2, &first["status"]), (StatusCode::OK, StatusCode::OK, &json!("landed")), "{first} {second}");
    assert_eq!(of(&first), of(&second));
    // From an older base: a rebased copy.
    let rebased = json!({ "base": init["changeset"], "message": "two", "files": { "two.txt": { "content": "2\n" } } });
    let two = land_as(&a, "k2", &rebased, root).await.1;
    land(json!({ "message": "later", "files": { "a.txt": { "content": text("later") }, "two.txt": { "content": "later\n" } } })).await;
    land(json!({ "message": "back", "files": { "a.txt": { "content": text("a") }, "one.txt": { "delete": true }, "two.txt": { "delete": true } } })).await;
    assert_eq!(of(&land_as(&a, "k1", &body, root).await.1), of(&first));
    assert_eq!(of(&land_as(&a, "k2", &rebased, root).await.1), of(&two));
    assert_eq!((times("one").await, times("two").await), (1, 1));
    assert_eq!(file_as(&a, "one.txt", root).await, None, "still taken back");

    let (s, v) = land_as(&a, "k1", &rebased, root).await;
    assert_eq!((s, &v["code"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("idempotency_key_reused")), "{v}");
    assert_eq!(land_as(&a, "", &body, root).await.0, StatusCode::BAD_REQUEST);
    // Another caller's name, another name, and none: landings of their own.
    assert_eq!(land_as(&a, "k1", &json!({ "message": "one", "files": { "acme.txt": { "content": "x\n" } } }), Some(&acme)).await.1["status"], "landed");
    for _ in 0..2 {
        land(json!({ "message": "again", "files": { "again.txt": { "content": "x\n" } } })).await;
    }
    assert_eq!((times("one").await, times("again").await), (2, 2));

    // A changeset names itself: taken back, it lands anew with a new key, as without one.
    let made = json!({ "base": init["changeset"], "message": "made", "files": { "made.txt": { "content": "m\n" } } });
    let made = a.req("POST", &format!("{P}/changesets"), Some(made), root).await.1;
    for (n, key) in ["m1", "m2"].into_iter().enumerate() {
        let (s, v) = land_as(&a, key, &json!({ "changeset": made["id"] }), root).await;
        assert_eq!((s, &v["status"]), (StatusCode::OK, &json!("landed")), "{v}");
        assert_eq!((times("made").await, file_as(&a, "made.txt", root).await.as_deref()), (n + 1, Some("m\n")));
        land(json!({ "message": "taken back", "files": { "made.txt": { "delete": true } } })).await;
    }

    // Its landing is gone from the branch: it lands anew, as the same changeset.
    let r = a.code.find_repo("acme", "api").unwrap();
    let to = a.code.store.resolve(&r.id, init["changeset"].as_str().unwrap()).unwrap();
    a.code.store.update_ref(&r.id, "refs/heads/main", code_store::Expect::Any, to).await.unwrap();
    assert_eq!(of(&land_as(&a, "k1", &body, root).await.1), of(&first));
    assert_eq!((times("one").await, file_as(&a, "one.txt", root).await.as_deref()), (1, Some("1\n")));
}

async fn file_as(a: &App, path: &str, token: Option<&str>) -> Option<String> {
    let (s, b) = a.raw("GET", &format!("{P}/blob/main/{path}"), None, token).await;
    s.is_success().then(|| String::from_utf8(b).unwrap())
}

/// On a queue repo a named landing becomes one change, and once that landed it's answered with where.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landing_with_a_name_is_queued_once() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let body = json!({ "message": "named", "files": { "n.txt": { "content": "n\n" } } });
    let (s, first) = land_as(&a, "q1", &body, None).await;
    assert_eq!((s, &first["status"]), (StatusCode::ACCEPTED, &json!("queued")), "{first}");
    let (_, again) = land_as(&a, "q1", &body, None).await;
    assert_eq!(again["change"]["id"], first["change"]["id"], "{again}");
    a.code.start_queues().unwrap();
    let c = a.wait_change(first["change"]["id"].as_str().unwrap(), "landed").await;
    drained(&a).await;
    let (s, landed) = land_as(&a, "q1", &body, None).await;
    assert_eq!((s, &landed["status"], &landed["changeset"]), (StatusCode::OK, &json!("landed"), &c["landed_as"]), "{landed}");
    assert_eq!(&main_log(&a).await[1..], ["named"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revert_on_a_queue_repo_jumps_the_line() {
    let a = queue_app("[queue]\nbatch_size = 1\n", Arc::new(QueueRunner::default())).await;
    let culprit = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "culprit", "files": { "c": { "content": "c\n" } }, "bypass": true }))).await;
    let x = change(&a, "waiting", json!({ "w": { "content": "w\n" } })).await;
    enqueue(&a, &x, "normal").await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let cs = a.code.store.resolve(&r.id, culprit["changeset"].as_str().unwrap()).unwrap().unwrap();
    let revert = a.code.revert(&r, &cs, None, "It broke ci.", false).await.unwrap();
    let v = a.code.land_revert(&r, &revert).await.unwrap();
    assert_eq!(v["status"], "queued");
    assert_eq!(v["position"], 1, "urgent, ahead of the waiting change");
    assert_eq!(v["change"]["queue"]["lane"], "urgent");
    assert_eq!(v["change"]["queue"]["enqueued_by"], "roll");
    a.code.start_queues().unwrap();
    drained(&a).await;
    assert_eq!(&main_log(&a).await[1..], ["culprit", "Revert \"culprit\"", "waiting"]);
    assert_eq!(file(&a, "c").await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn find_culprit_bisects_from_the_last_green_head() {
    let runner = Arc::new(QueueRunner::default());
    let a = app(None);
    a.repo("acme", "api").await;
    a.code.set_runner(runner.clone());
    let green = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") } } }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    // No known green head yet: nothing to bisect from.
    let head = a.code.store.resolve(&r.id, green["changeset"].as_str().unwrap()).unwrap().unwrap();
    let failing: std::collections::BTreeSet<String> = ["ci".to_string()].into();
    assert_eq!(a.code.find_culprit(&r, &head, &failing).await.unwrap(), None);
    a.code.db.set_last_green(&r.id, green["changeset"].as_str().unwrap()).unwrap();
    let mut last = None;
    let mut culprit = None;
    for i in 0..16 {
        let mut files = json!({ format!("f/{i}"): { "content": "x\n" } });
        if i == 11 {
            files["bad/x"] = json!({ "content": "!\n" });
        }
        let v = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": format!("c{i}"), "files": files }))).await;
        if i == 11 {
            culprit = v["changeset"].as_str().map(str::to_string);
        }
        last = v["changeset"].as_str().map(str::to_string);
    }
    let bad = a.code.store.resolve(&r.id, &last.unwrap()).unwrap().unwrap();
    let before = runner.runs.load(Ordering::SeqCst);
    let found = a.code.find_culprit(&r, &bad, &failing).await.unwrap().unwrap();
    assert_eq!(code_control::cs_id(&found), culprit.unwrap());
    assert!(runner.runs.load(Ordering::SeqCst) - before <= 6, "two rounds of three heads at once");
}

/// Changes through the queue (batch size 8) with 2% culprits: every other change lands exactly
/// once, in queue order, on a linear main. `CODE_QUEUE_N` sets how many (`pnpm test:code --stress`
/// runs 2,000; the default keeps `cargo test` quick, since every test materializes the tree).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_with_culprits() {
    let n: usize = std::env::var("CODE_QUEUE_N").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let runner = Arc::new(QueueRunner::default());
    // `docs` reads only README.md, which no change here touches: roll CI skips it in every batch.
    let a = queue_app("[checks.docs]\nimage = \"busybox\"\nrun = \"true\"\npaths = [\"/README.md\"]\n", runner.clone()).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    // Deterministic culprits: ~2%.
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut culprits = std::collections::BTreeSet::new();
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let bad = seed.is_multiple_of(50);
        let mut files = json!({ format!("f/{}/{i}", i % 64): { "content": format!("{i}\n") } });
        if bad {
            files["bad/x"] = json!({ "content": format!("{i}\n") });
            culprits.insert(i);
        }
        let c = a.code.create_change(&r, &Caller::Admin, &json!({ "title": format!("change {i}"), "message": format!("change {i}"), "files": files }), None).await.unwrap();
        a.code.enqueue(&r, &c, code_control::model::Lane::Normal, &Caller::Admin).await.unwrap();
        ids.push(c.id);
    }
    let t0 = Instant::now();
    a.code.start_queues().unwrap();
    let mut last = Value::Null;
    for _ in 0..60_000 {
        last = queue(&a).await;
        if last["stats"]["depth"] == 0 && last["batch"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(last["stats"]["depth"], 0, "the queue drained: {}", last["stats"]);
    let secs = t0.elapsed().as_secs_f64();
    let landed = n - culprits.len();
    let runs = runner.runs.load(Ordering::SeqCst);
    println!(
        "merge queue: {landed} changes landed ({} culprits ejected) in {secs:.1}s = {:.0} merges/s · {} test plans · {runs} check runs = {:.2} per landing",
        culprits.len(),
        landed as f64 / secs,
        runner.plans.load(Ordering::SeqCst),
        runs as f64 / landed as f64
    );
    for (i, id) in ids.iter().enumerate() {
        let c = a.code.change_or_404(id).unwrap();
        let want = if culprits.contains(&i) { "ejected" } else { "landed" };
        assert_eq!(c.queue.as_ref().map(|q| q.state.as_str()), Some(want), "change {i}");
    }
    let log = main_log(&a).await;
    assert_eq!(log.len(), 1 + landed, "each change landed exactly once");
    let order: Vec<usize> = log[1..].iter().map(|m| m.strip_prefix("change ").unwrap().parse().unwrap()).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "queue order");
    assert!(order.iter().all(|i| !culprits.contains(i)));
    // Linear: every changeset on main has one parent.
    let head = a.code.head(&r).unwrap().unwrap();
    let mut cur = Some(head);
    while let Some(c) = cur {
        let m = a.code.store.meta(&r.id, &c).unwrap().unwrap();
        assert!(m.cs.parents.len() <= 1);
        cur = m.cs.parents.first().copied();
    }
    assert!(a.code.store.read_file(&r.id, &head, "bad/x").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lanes_can_change_without_losing_place() {
    let a = queue_app("[queue]\nbatch_size = 1\n", Arc::new(QueueRunner::default())).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    let y = change(&a, "y", json!({ "y": { "content": "y\n" } })).await;
    let z = change(&a, "z", json!({ "z": { "content": "z\n" } })).await;
    for c in [&x, &y, &z] {
        enqueue(&a, c, "normal").await;
    }
    let before = a.ok("GET", &format!("/v1/code/changes/{}", id(&z)), None).await;
    assert_eq!(before["queue"]["position"], 3);
    let moved = a.ok("PATCH", &format!("/v1/code/changes/{}/enqueue", id(&z)), Some(json!({ "lane": "urgent" }))).await;
    assert_eq!((moved["queue"]["lane"].as_str(), moved["queue"]["position"].as_u64()), (Some("urgent"), Some(1)));
    assert_eq!(moved["queue"]["enqueued_at"], before["queue"]["enqueued_at"], "it keeps when it was queued");
    assert_eq!(moved["queue"]["id"], before["queue"]["id"]);
    // Back to normal: behind x and y again, where its time puts it.
    let back = a.ok("PATCH", &format!("/v1/code/changes/{}/enqueue", id(&z)), Some(json!({ "lane": "normal" }))).await;
    assert_eq!(back["queue"]["position"], 3);
    // y moves up ahead of x, but x stays ahead of z.
    a.ok("PATCH", &format!("/v1/code/changes/{}/enqueue", id(&y)), Some(json!({ "lane": "urgent" }))).await;
    let q = queue(&a).await;
    let order: Vec<Value> = q["entries"].as_array().unwrap().iter().map(|e| e["change"].clone()).collect();
    assert_eq!(order, vec![json!(id(&y)), json!(id(&x)), json!(id(&z))]);
    let audit = a.ok("GET", &format!("{P}/audit"), None).await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["action"] == "queue_lane"));
    // Enqueued straight into the urgent lane: ahead of the normal lane, behind y.
    let u = change(&a, "u", json!({ "u": { "content": "u\n" } })).await;
    assert_eq!(enqueue(&a, &u, "urgent").await["position"], 2);
    // Enqueueing again is a no-op that reports the same entry (and keeps its lane).
    let xq = a.ok("GET", &format!("/v1/code/changes/{}", id(&x)), None).await["queue"]["id"].clone();
    assert_eq!(enqueue(&a, &x, "urgent").await["queue_id"], xq);
    // Errors: no lane, a bad lane (on enqueue too), a change that isn't queued.
    let (s, _) = a.req("PATCH", &format!("/v1/code/changes/{}/enqueue", id(&x)), Some(json!({})), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("PATCH", &format!("/v1/code/changes/{}/enqueue", id(&x)), Some(json!({ "lane": "vip" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", id(&x)), Some(json!({ "lane": "vip" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let w = change(&a, "w", json!({ "w": { "content": "w\n" } })).await;
    let (s, _) = a.req("PATCH", &format!("/v1/code/changes/{}/enqueue", id(&w)), Some(json!({ "lane": "urgent" })), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    a.code.start_queues().unwrap();
    drained(&a).await;
    assert_eq!(&main_log(&a).await[1..], ["y", "u", "x", "z"]);
}

/// The landing settings only parse `[queue]` and `[main]`; a check table the runner rejects
/// must still show as the settings' error instead of a healthy queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_table_the_runner_rejects_shows_in_the_settings() {
    let a = queue_app("[queue]\nchecks = [\"ci\"]\n", Arc::new(QueueRunner::default())).await;
    assert_eq!(queue(&a).await["settings"]["error"], Value::Null);
    let broken = "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\ntimeout = \"60s\"\n[queue]\nchecks = [\"ci\"]\n";
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "oops", "files": { "roll.toml": { "content": broken } }, "bypass": true }))).await;
    let q = queue(&a).await;
    assert!(q["settings"]["error"].as_str().unwrap().contains("timeout"), "{q}");
    // The [queue] table itself still applies.
    assert_eq!(q["settings"]["checks"], json!(["ci"]));
}

/// Wait until a change's queue entry is in `state`.
async fn wait_entry(a: &App, id: &str, state: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..3000 {
        last = a.ok("GET", &format!("/v1/code/changes/{id}"), None).await;
        if last["queue"]["state"] == state {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("change {id}'s entry never became {state}: {last}");
}

/// The batch size halves after every red batch (never below 1), doubles after every green one,
/// never goes above `[queue] batch_size`, and follows a lowered `batch_size` at once. The next
/// batch takes no more than the current size.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_batch_size_halves_on_red_and_doubles_on_green() {
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("[queue]\nbatch_size = 4\n", runner.clone()).await;
    a.code.start_queues().unwrap();
    let size = |q: &Value| q["stats"]["batch_size"].as_u64().unwrap();
    assert_eq!(size(&queue(&a).await), 4, "starts at the most");
    for (i, want) in [2u64, 1, 1].into_iter().enumerate() {
        let c = change(&a, &format!("culprit {i}"), json!({ format!("bad/{i}"): { "content": "!\n" } })).await;
        enqueue(&a, &c, "normal").await;
        wait_entry(&a, &id(&c), "ejected").await;
        let q = wait_queue(&a, "the halved size", |q| q["batch"].is_null() && size(q) == want).await;
        assert_eq!(size(&q), want, "after red batch {i}");
    }
    // At size 1, two waiting changes take two batches (1, then 2); the size ends at 4.
    a.ok("POST", &format!("{P}/queue/pause"), None).await;
    let x = change(&a, "green x", json!({ "x": { "content": "x\n" } })).await;
    let y = change(&a, "green y", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &x, "normal").await;
    enqueue(&a, &y, "normal").await;
    let plans = runner.plans.load(Ordering::SeqCst);
    a.ok("POST", &format!("{P}/queue/resume"), None).await;
    a.wait_change(&id(&y), "landed").await;
    let q = wait_queue(&a, "the doubled size", |q| q["batch"].is_null() && size(q) == 4).await;
    assert_eq!(runner.plans.load(Ordering::SeqCst) - plans, 2, "one batch per change at size 1, then 2");
    assert_eq!(q["stats"]["max_batch_size"], 4);
    // Green at the cap stays at the cap.
    let z = change(&a, "green z", json!({ "z": { "content": "z\n" } })).await;
    enqueue(&a, &z, "normal").await;
    a.wait_change(&id(&z), "landed").await;
    assert_eq!(size(&wait_queue(&a, "idle", |q| q["batch"].is_null()).await), 4);
    // Lowering `[queue] batch_size` caps the current size right away.
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "smaller batches", "files": { "roll.toml": { "content": toml("[queue]\nbatch_size = 2\n") } }, "bypass": true }))).await;
    let q = queue(&a).await;
    assert_eq!((size(&q), q["stats"]["max_batch_size"].as_u64()), (2, Some(2)));
}

/// Pausing stops new batches but lets the one under test finish; the queue's state goes
/// testing → landing → paused, and the `queue` events say so.
/// Someone who manages the repo resets its CI state: the runner drops what it keeps for the repo,
/// and the audit log says who.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resetting_ci_drops_what_the_runner_keeps_for_the_repo() {
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("", runner.clone()).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let v = a.ok("POST", &format!("{P}/ci/reset"), None).await;
    assert_eq!((v["repo"].as_str(), v["reset"].as_bool()), (Some("acme/api"), Some(true)));
    assert_eq!(*runner.dropped.lock(), [r.id]);
    let audit = a.ok("GET", &format!("{P}/audit"), None).await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["action"] == "ci_reset"), "{audit}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_lets_the_batch_under_test_finish() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("[queue]\nbatch_size = 1\n", runner).await;
    let mut events = a.code.subscribe();
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    let y = change(&a, "y", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &x, "normal").await;
    enqueue(&a, &y, "normal").await;
    a.code.start_queues().unwrap();
    wait_queue(&a, "testing", |q| q["state"] == "testing" && q["batch"]["tip"].is_string()).await;
    let q = a.ok("POST", &format!("{P}/queue/pause"), None).await;
    assert_eq!((q["state"].as_str(), q["paused"].as_bool()), (Some("testing"), Some(true)), "the batch in flight shows over the pause");
    gate.add_permits(100);
    a.wait_change(&id(&x), "landed").await;
    let q = wait_queue(&a, "paused and idle", |q| q["batch"].is_null()).await;
    assert_eq!(q["state"], "paused");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", id(&y)), None).await;
    assert_eq!((c["state"].as_str(), c["queue"]["state"].as_str()), (Some("queued"), Some("waiting")), "no new batch while paused");
    let mut states = Vec::new();
    while let Ok(e) = events.try_recv() {
        if e.kind == "queue" {
            states.push(e.data["state"].as_str().unwrap().to_string());
        }
    }
    let at = |s: &str| states.iter().position(|x| x == s).unwrap_or_else(|| panic!("no {s} event: {states:?}"));
    assert!(at("idle") < at("testing") && at("testing") < at("landing") && at("landing") < states.iter().rposition(|x| x == "paused").unwrap(), "{states:?}");
    let q = a.ok("POST", &format!("{P}/queue/resume"), None).await;
    assert_eq!(q["paused"], false);
    a.wait_change(&id(&y), "landed").await;
    // Both are audited.
    let audit = a.ok("GET", &format!("{P}/audit"), None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["queue_resume", "queue_pause"]);
}

/// Dequeueing a change while its batch is being bisected: the bisect stops, the batch is
/// rebuilt without it (bisecting → waiting → testing), and the culprit is still found.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dequeueing_during_a_bisect_rebuilds_the_batch() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("", runner).await;
    let mut ids = Vec::new();
    for i in 0..4 {
        let mut files = json!({ format!("f/{i}"): { "content": "x\n" } });
        if i == 2 {
            files["bad/2"] = json!({ "content": "!\n" });
        }
        let c = change(&a, &format!("change {i}"), files).await;
        enqueue(&a, &c, "normal").await;
        ids.push(id(&c));
    }
    a.code.start_queues().unwrap();
    // The whole batch is the prefix under test while its first run waits at the gate.
    wait_queue(&a, "the whole batch under test", |q| q["state"] == "testing" && q["batch"]["testing_prefix"] == 4).await;
    assert_eq!(a.ok("GET", P, None).await["stats"]["queue_batch"], 4);
    // The whole batch failed, and so did nothing on the base (asked afresh): the half being
    // bisected is the prefix under test.
    gate.add_permits(2);
    wait_queue(&a, "bisecting half", |q| q["state"] == "bisecting" && q["batch"]["testing_prefix"] == 2).await;
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{}", ids[3]), None).await["queue"]["state"], "bisecting");
    let v = a.ok("DELETE", &format!("/v1/code/changes/{}/enqueue", ids[0]), None).await;
    assert_eq!((v["state"].as_str(), &v["queue"]), (Some("open"), &Value::Null));
    let (s, _) = a.req("DELETE", &format!("/v1/code/changes/{}/enqueue", ids[0]), None, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "not queued any more");
    // The half under test finishes; the batch is thrown away and rebuilt from the three left.
    gate.add_permits(1);
    let q = wait_queue(&a, "the rebuilt batch", |q| q["state"] == "testing" && q["batch"]["changes"].as_array().is_some_and(|c| c.len() == 3)).await;
    assert_eq!(q["batch"]["changes"], json!([ids[1], ids[2], ids[3]]));
    assert_eq!(a.ok("GET", P, None).await["stats"]["queue_batch"], 3);
    gate.add_permits(1000);
    drained(&a).await;
    assert_eq!(a.ok("GET", P, None).await["stats"]["queue_batch"], 0, "nothing in flight");
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{}", ids[2]), None).await["queue"]["state"], "ejected");
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{}", ids[0]), None).await["state"], "open");
    assert_eq!(&main_log(&a).await[1..], ["change 1", "change 3"]);
}

/// A restart while a batch is under test (here, bisected: the process "dies" with its runner
/// never returning): a new process opens the same state, its entries go back in line and are
/// tested again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_during_a_bisect_retests_the_batch() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("", runner).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    let y = change(&a, "y", json!({ "y": { "content": "y\n" }, "bad/y": { "content": "!\n" } })).await;
    enqueue(&a, &x, "normal").await;
    enqueue(&a, &y, "normal").await;
    a.code.start_queues().unwrap();
    // The batch's run and the base's.
    gate.add_permits(2);
    wait_queue(&a, "bisecting", |q| q["state"] == "bisecting").await;
    let code = open_in(a.dir.path(), |_| {});
    code.set_runner(Arc::new(QueueRunner::default()));
    code.start_queues().unwrap();
    let b = App { router: code_control::api::router(code.clone()), code, dir: tempfile::tempdir().unwrap() };
    let x = b.wait_change(&id(&x), "landed").await;
    assert_eq!(x["queue"]["state"], "landed");
    let y = b.wait_change(&id(&y), "open").await;
    assert_eq!(y["queue"]["state"], "ejected");
    assert_eq!(&main_log(&b).await[1..], ["x"]);
    assert_eq!(x["landed_as"], b.ok("GET", P, None).await["head"]);
}

/// A failed step (here the runner can't plan at all) is roll's: the batch goes back in line and
/// is tried again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_step_puts_the_batch_back_and_retries() {
    let runner = Arc::new(QueueRunner { fail_plans: AtomicUsize::new(2), ..QueueRunner::default() });
    let a = queued_app(quick_retry(), json!({ "roll.toml": { "content": toml("") } }), runner.clone()).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    let c = a.wait_change(&id(&x), "landed").await;
    assert_eq!(c["queue"]["state"], "landed");
    assert_eq!(runner.plans.load(Ordering::SeqCst), 3, "two failed tries, then the test that passed");
    assert_eq!(&main_log(&a).await[1..], ["x"]);
}

/// A queued change whose head reached the default branch some other way counts as landed when
/// its batch is built (testing → landed), and isn't landed twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_already_on_main_counts_as_landed() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let cs = a.code.store.resolve(&r.id, x["head"].as_str().unwrap()).unwrap().unwrap();
    a.code.store.land(&r.id, "main", cs).await.unwrap();
    a.code.start_queues().unwrap();
    let c = a.wait_change(&id(&x), "landed").await;
    assert_eq!(c["queue"]["state"], "landed");
    assert_eq!(c["landed_as"], code_control::cs_id(&cs));
    drained(&a).await;
    assert_eq!(&main_log(&a).await[1..], ["x"]);
}

/// Every reason a waiting change leaves at the gate: it no longer exists, a required check went
/// red, it was marked draft or closed behind the queue's back. A closed change stays closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blockers_that_appear_while_waiting_eject_at_the_gate() {
    let a = queue_app("[queue]\nrequire_change_checks = true\n", Arc::new(QueueRunner::default())).await;
    let mut cs = Vec::new();
    for name in ["gone", "red", "draft", "closed", "fine"] {
        let c = change(&a, name, json!({ name: { "content": format!("{name}\n") } })).await;
        a.ok("POST", &format!("/v1/code/changes/{}/checks", id(&c)), Some(json!({ "name": "ci", "status": "success" }))).await;
        enqueue(&a, &c, "normal").await;
        cs.push(id(&c));
    }
    let gone_entry = a.ok("GET", &format!("/v1/code/changes/{}", cs[0]), None).await["queue"]["id"].clone();
    a.code.db.sql().execute("DELETE FROM changes WHERE id = ?", [&cs[0]]).unwrap();
    a.ok("POST", &format!("/v1/code/changes/{}/checks", cs[1]), Some(json!({ "name": "ci", "status": "failure" }))).await;
    a.code.db.update_change_meta(&cs[2], None, None, Some(true), None, None).unwrap();
    a.code.db.set_change_state(&cs[3], code_control::model::ChangeState::Closed, None, None).unwrap();
    a.code.start_queues().unwrap();
    a.wait_change(&cs[4], "landed").await;
    let q = drained(&a).await;
    let gone = q["recent"].as_array().unwrap().iter().find(|e| e["id"] == gone_entry).unwrap();
    assert_eq!((gone["state"].as_str(), gone["error"].as_str()), (Some("ejected"), Some("the change no longer exists")));
    let red = a.wait_change(&cs[1], "open").await;
    assert_eq!(red["queue"]["state"], "ejected");
    assert!(red["queue"]["error"].as_str().unwrap().contains("ci (failure)"), "{red}");
    let draft = a.wait_change(&cs[2], "open").await;
    assert_eq!(draft["queue"]["state"], "ejected");
    assert!(draft["queue"]["error"].as_str().unwrap().contains("draft"), "{draft}");
    let closed = wait_entry(&a, &cs[3], "ejected").await;
    assert_eq!(closed["state"], "closed", "ejecting doesn't reopen it");
    assert!(closed["queue"]["error"].as_str().unwrap().contains("closed"), "{closed}");
    assert_eq!(&main_log(&a).await[1..], ["fine"]);
}

/// A fork's change (untrusted) approved to run, then revised while it waits: the approval was
/// for the old head, so the gate ejects it and the new code never reaches main.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_that_stop_being_mergeable_while_waiting_are_ejected() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let u = a
        .code
        .create_change_as(&r, &Caller::Admin, &json!({ "title": "fork", "message": "fork", "files": { "f": { "content": "f\n" } } }), None, false)
        .await
        .unwrap();
    a.ok("POST", &format!("/v1/code/changes/{}/approve-run", u.id), None).await;
    let v = enqueue(&a, &json!({ "id": u.id }), "normal").await;
    assert_eq!(v["status"], "queued");
    // The fork pushes a new revision while it waits: its approval was for the old head.
    a.ok("POST", &format!("/v1/code/changes/{}/revise", u.id), Some(json!({ "message": "sneaky", "files": { "f": { "content": "evil\n" } } }))).await;
    a.code.start_queues().unwrap();
    drained(&a).await;
    // The queue empties before the change itself is back to open: wait for both.
    let mut c = wait_entry(&a, &u.id, "ejected").await;
    for _ in 0..500 {
        if c["state"] == "open" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        c = a.ok("GET", &format!("/v1/code/changes/{}", u.id), None).await;
    }
    assert_eq!(c["state"], "open");
    assert_eq!(c["queue"]["state"], "ejected");
    assert!(c["queue"]["error"].as_str().unwrap().contains("approve"), "{c}");
    assert_eq!(file(&a, "f").await, None);
}

/// A batch holding a fork's change (approved to run) reaches the runner as a landing that isn't
/// all the repo's own; a batch of the repo's own changes is trusted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_holding_a_forks_change_is_tested_as_untrusted() {
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("", runner.clone()).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let u = a.code.create_change_as(&r, &Caller::Admin, &json!({ "title": "fork", "message": "fork", "files": { "f": { "content": "f\n" } } }), None, false).await.unwrap();
    a.ok("POST", &format!("/v1/code/changes/{}/approve-run", u.id), None).await;
    enqueue(&a, &json!({ "id": u.id }), "normal").await;
    a.code.start_queues().unwrap();
    drained(&a).await;
    assert_eq!(file(&a, "f").await.as_deref(), Some("f\n"));
    let seen = std::mem::take(&mut *runner.seen.lock());
    assert!(!seen.is_empty() && seen.iter().all(|s| *s == (Stage::Landing, false)), "{seen:?}");
    let c = change(&a, "ours", json!({ "g": { "content": "g\n" } })).await;
    enqueue(&a, &c, "normal").await;
    drained(&a).await;
    let seen = runner.seen.lock().clone();
    assert!(!seen.is_empty() && seen.iter().all(|s| *s == (Stage::Landing, true)), "{seen:?}");
}

/// A required check that goes red while the change's batch is under test keeps it from
/// landing: the batch goes back in line and the gate ejects it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_going_red_during_the_test_keeps_the_change_off_main() {
    let (runner, gate) = QueueRunner::gated();
    let a = queue_app("[queue]\nrequire_change_checks = true\n", runner).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    let y = change(&a, "y", json!({ "y": { "content": "y\n" } })).await;
    for c in [&x, &y] {
        a.ok("POST", &format!("/v1/code/changes/{}/checks", id(c)), Some(json!({ "name": "ci", "status": "success" }))).await;
        enqueue(&a, c, "normal").await;
    }
    a.code.start_queues().unwrap();
    wait_queue(&a, "testing both", |q| q["state"] == "testing" && q["batch"]["changes"].as_array().is_some_and(|c| c.len() == 2)).await;
    a.ok("POST", &format!("/v1/code/changes/{}/checks", id(&x)), Some(json!({ "name": "ci", "status": "failure" }))).await;
    gate.add_permits(1000);
    a.wait_change(&id(&y), "landed").await;
    let x = a.wait_change(&id(&x), "open").await;
    assert_eq!(x["queue"]["state"], "ejected");
    assert!(x["queue"]["error"].as_str().unwrap().contains("ci (failure)"), "{x}");
    assert_eq!(&main_log(&a).await[1..], ["y"]);
    assert_eq!(file(&a, "x").await, None);
}

/// A batch whose checks outlive `[queue] timeout` fails them, and its change is ejected with
/// the timeout as the output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_that_runs_out_of_time_is_ejected() {
    let (runner, _gate) = QueueRunner::gated();
    let a = queue_app("[queue]\ntimeout = 1\n", runner).await;
    let head = a.ok("GET", P, None).await["head"].as_str().unwrap().to_string();
    let r = a.code.find_repo("acme", "api").unwrap();
    a.code.db.set_last_green(&r.id, &head).unwrap();
    let x = change(&a, "slow", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    let x = a.wait_change(&id(&x), "open").await;
    assert_eq!(x["queue"]["state"], "ejected");
    assert_eq!(x["queue"]["error"], "failed the queue's checks: ci");
    assert!(x["queue"]["output"].as_str().unwrap().contains("timeout (1s) ran out"), "{x}");
}

/// roll CI: a check whose history says it's flaky is run once more when it fails, and says so;
/// it's never retried twice. The repo's counters (`GET …/ci`) count both runs of each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flaky_failure_is_retried_once() {
    let runner = Arc::new(QueueRunner::default());
    let a = app(None);
    a.repo("acme", "api").await;
    a.code.set_runner(runner.clone());
    let v = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") } } }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let cs = a.code.store.resolve(&r.id, v["changeset"].as_str().unwrap()).unwrap().unwrap();
    // It failed then passed on the same inputs in 3 of its 8 failures.
    a.code.db.update_ci_stats(&r.id, "ci", |s| {
        s.runs = 40;
        s.failures = 8;
        s.landing.failures = 8;
        s.landing.flakes = 3;
    }).unwrap();
    let settings = a.code.settings(&r).await;
    runner.flaky.store(1, Ordering::SeqCst);
    let under = code_control::queue::Under::main();
    let k = a.code.test_at(&r, &settings, &cs, None, None, under).await.unwrap().checks.remove(0);
    assert_eq!(k.status, CheckStatus::Success);
    let d = k.decision.as_ref().unwrap();
    assert!(d.retried && d.reason.contains("flaky: it failed, then passed on a retry"), "{d:?}");
    assert!(k.summary.as_deref().unwrap().starts_with("flaky: it failed, then passed on a retry (it's flaky: 3 of its last"), "{k:?}");
    assert_eq!(runner.runs.load(Ordering::SeqCst), 2);

    runner.flaky.store(2, Ordering::SeqCst);
    let k = a.code.test_at(&r, &settings, &cs, None, None, under).await.unwrap().checks.remove(0);
    assert_eq!(k.status, CheckStatus::Failure);
    assert!(k.decision.as_ref().unwrap().retried && k.summary.as_deref().unwrap().starts_with("failed twice: retried once because it's flaky"), "{k:?}");
    assert_eq!(runner.runs.load(Ordering::SeqCst), 4, "never a third run");

    let ci = a.ok("GET", &format!("{P}/ci"), None).await;
    assert_eq!((ci["counters"]["ran"].as_u64(), ci["counters"]["retried"].as_u64()), (Some(4), Some(2)), "{ci}");
    assert_eq!(ci["rules"]["checks"]["ci"]["reuse"], true);
}

/// acme/api (post_merge) with these files landed and `runner` plugged in: the app, the repo and
/// its head.
async fn plain(runner: Arc<QueueRunner>, files: Value) -> (App, RepoRow, code_store::ChangesetId) {
    let a = app(None);
    a.repo("acme", "api").await;
    a.code.set_runner(runner);
    let v = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": files }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let cs = a.code.store.resolve(&r.id, v["changeset"].as_str().unwrap()).unwrap().unwrap();
    (a, r, cs)
}

async fn land_files(a: &App, r: &RepoRow, files: Value) -> code_store::ChangesetId {
    let v = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "m", "files": files }))).await;
    a.code.store.resolve(&r.id, v["changeset"].as_str().unwrap()).unwrap().unwrap()
}

/// Run a change's head's checks as roll CI does (the change stage), recording them on it.
async fn check_change_head(a: &App, r: &RepoRow, runner: &QueueRunner, c: &Change) {
    let settings = a.code.settings(r).await;
    let cs = a.code.store.resolve(&r.id, &c.head).unwrap().unwrap();
    let job = code_control::ci::Job { repo: r, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: c.trusted, change: Some(c), base: None, only: None, probe: false, changes: &[], rerun: None, look: false };
    let report = |k: &Check| {
        a.code.put_check(c, Some(&c.head), k).unwrap();
    };
    a.code.ci_check(&job, runner, &|| true, &report).await.unwrap();
}

fn queue_stage(base: code_store::ChangesetId, trusted: bool) -> code_control::queue::Under<'static> {
    code_control::queue::Under { stage: code_control::ci::Stage::Queue, base: Some(base), trusted, removed: None, probe: false, changes: &[] }
}

/// roll CI: a check skipped because what it `needs` failed never passes. On a change's head it
/// stays unsatisfied (a required `test` keeps the change out of the queue); where a landing is
/// decided `needs` only orders the checks, so `test` runs even while `build` is red.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_needs_skip_never_lets_a_change_or_a_batch_through() {
    let runner = Arc::new(QueueRunner::default());
    let text = "[checks.build]\nimage = \"busybox\"\nrun = \"true\"\n[checks.test]\nimage = \"busybox\"\nrun = \"true\"\nneeds = [\"build\"]\n";
    let (a, _, main) = plain(runner.clone(), json!({ "roll.toml": { "content": text }, "bad-build": { "content": "red\n" } })).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue", "required_checks": ["test"] }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let c = a.code.change_or_404(&id(&change(&a, "breaks test", json!({ "bad-test": { "content": "x\n" } })).await)).unwrap();
    check_change_head(&a, &r, &runner, &c).await;
    let test = a.code.change_or_404(&c.id).unwrap().checks.into_iter().find(|k| k.name == "test").unwrap();
    assert_eq!((test.status, test.decision.as_ref().map(|d| d.kind)), (CheckStatus::Skipped, Some(DecisionKind::Blocked)));
    assert!(!test.satisfied());
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", c.id), Some(json!({ "lane": "normal" })), None).await;
    assert_ne!(s, StatusCode::ACCEPTED, "{v}");
    assert!(v.to_string().contains("test (skipped)"), "{v}");

    let settings = a.code.settings(&r).await;
    let cs = a.code.store.resolve(&r.id, &c.head).unwrap().unwrap();
    let res = a.code.test_at(&r, &settings, &cs, None, None, queue_stage(main, true)).await.unwrap();
    let test = res.checks.iter().find(|k| k.name == "test").unwrap();
    assert_eq!((test.status, test.decision.as_ref().map(|d| d.kind)), (CheckStatus::Failure, Some(DecisionKind::Run)), "it ran");
    assert!(res.failed().contains("test"));
}

/// roll CI: a merge queue timeout that comes before any check was planned fails the batch: an
/// empty result is never a pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queue_timeout_before_any_check_fails_the_batch() {
    let runner = Arc::new(QueueRunner::default());
    runner.plan_delay_ms.store(3000, Ordering::SeqCst);
    let a = queue_app("[queue]\ntimeout = 1\n", runner).await;
    let head = a.ok("GET", P, None).await["head"].as_str().unwrap().to_string();
    let r = a.code.find_repo("acme", "api").unwrap();
    // No known green head: the base is tested too, and its own timeout excuses nothing.
    let x = change(&a, "slow to plan", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    let x = a.wait_change(&id(&x), "open").await;
    assert_eq!(x["queue"]["state"], "ejected");
    assert_eq!(x["queue"]["error"], "failed the queue's checks: ci", "{x}");
    assert!(x["queue"]["output"].as_str().unwrap().contains("timeout (1s) ran out before it ran"), "{x}");
    assert_eq!(a.code.head(&r).unwrap().map(|h| code_control::cs_id(&h)).as_deref(), Some(head.as_str()), "nothing landed");
}

/// roll CI: a `paths` pattern whose fixed part isn't in the tree (a typo) can never match, so
/// its check counts as affected and runs, saying why; `GET …/ci` lists it as a problem.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paths_pattern_that_names_nothing_runs_its_check_and_says_so() {
    let runner = Arc::new(QueueRunner::default());
    let paths = "paths = [\"scr/**\", \"src/a.rs/**\", \"src/*/x.rs\"]\n";
    let (a, r, main) = plain(runner.clone(), json!({ "roll.toml": { "content": toml(paths) }, "src/a.rs": { "content": "a\n" } })).await;
    let tip = land_files(&a, &r, json!({ "docs/a.md": { "content": "docs\n" } })).await;
    let settings = a.code.settings(&r).await;
    let res = a.code.test_at(&r, &settings, &tip, None, None, queue_stage(main, true)).await.unwrap();
    let k = &res.checks[0];
    assert_eq!(k.status, CheckStatus::Success);
    let reason = &k.decision.as_ref().unwrap().reason;
    assert!(reason.starts_with("runs: paths scr/**, src/a.rs/** names nothing in this tree"), "{reason}");
    // A typo after a wildcard isn't guessed at, only shown, as are the dead ones.
    let ci = a.ok("GET", &format!("{P}/ci"), None).await;
    let problems: Vec<String> = ci["problems"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect();
    assert!(problems.iter().any(|p| p.contains("paths \"scr/**\"")) && problems.iter().any(|p| p.contains("paths \"src/a.rs/**\"")), "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("paths \"src/*/x.rs\" matches no file")), "{problems:?}");

    // A directory the change removed isn't a typo.
    let (a, r, main) = plain(runner.clone(), json!({ "roll.toml": { "content": toml("paths = [\"src/**\"]\n") }, "src/a.rs": { "content": "a\n" } })).await;
    let tip = land_files(&a, &r, json!({ "src/a.rs": { "delete": true } })).await;
    let settings = a.code.settings(&r).await;
    let k = a.code.test_at(&r, &settings, &tip, None, None, queue_stage(main, true)).await.unwrap().checks.remove(0);
    assert!(k.decision.as_ref().unwrap().reason.starts_with("runs: paths src/** its directory was removed by this change"), "{k:?}");
}

/// roll CI: what decides a landing never takes a change head's pass, even for the identical
/// tree: the merge queue's tip and the default branch's head run the check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landing_never_takes_a_change_heads_pass() {
    let runner = Arc::new(QueueRunner::default());
    let (a, r, main) = plain(runner.clone(), json!({ "roll.toml": { "content": toml("") } })).await;
    let settings = a.code.settings(&r).await;
    for (i, under) in [queue_stage(main, true), code_control::queue::Under::main()].into_iter().enumerate() {
        let c = a.code.change_or_404(&id(&change(&a, "c", json!({ format!("x{i}"): { "content": "x\n" } })).await)).unwrap();
        check_change_head(&a, &r, &runner, &c).await;
        let before = runner.runs.load(Ordering::SeqCst);
        let cs = a.code.store.resolve(&r.id, &c.head).unwrap().unwrap();
        let k = a.code.test_at(&r, &settings, &cs, None, None, under).await.unwrap().checks.remove(0);
        assert_eq!((k.status, k.decision.as_ref().map(|d| d.kind)), (CheckStatus::Success, Some(DecisionKind::Run)), "{:?}", under.stage);
        assert_eq!(runner.runs.load(Ordering::SeqCst), before + 1);
    }
}

/// A run of the change's head's `ci` check: whether it ran, and the check.
async fn ci_of(a: &App, r: &RepoRow, runner: &QueueRunner, files: Value) -> (bool, Check, Value) {
    let c = a.code.change_or_404(&id(&change(a, "c", files).await)).unwrap();
    let before = runner.runs.load(Ordering::SeqCst);
    check_change_head(a, r, runner, &c).await;
    let c = a.code.change_or_404(&c.id).unwrap();
    let receipt = a.ok("GET", &format!("/v1/code/changes/{}/receipt", c.id), None).await;
    (runner.runs.load(Ordering::SeqCst) > before, c.checks[0].clone(), receipt)
}

fn used(read: &[&str], missing: &[&str]) -> Option<ci_watch::Report> {
    let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    Some(ci_watch::Report { read: own(read), missing: own(missing), ..Default::default() })
}

/// docs/code/proofs.md: a pass stands for a change that touches nothing its run used, and only
/// for one; the change's receipt says which files nothing checked; a landing still runs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_stands_until_a_file_its_run_used_changes() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_runs.audit_one_in = 0);
    a.repo("acme", "api").await;
    a.code.set_runner(runner.clone());
    *runner.uses.lock() = used(&["src/a.rs"], &["src/a.toml", "target/x"]);
    let base = land_files(&a, &a.code.find_repo("acme", "api").unwrap(), json!({ "roll.toml": { "content": toml("") }, "src/a.rs": { "content": "a\n" }, "src/b.rs": { "content": "b\n" } })).await;
    let r = a.code.find_repo("acme", "api").unwrap();

    let (ran, k, receipt) = ci_of(&a, &r, &runner, json!({ "src/a.rs": { "content": "a2\n" }, "src/b.rs": { "content": "b2\n" }, "notes.md": { "content": "n\n" } })).await;
    let run = k.decision.as_ref().unwrap().run.unwrap();
    assert!(ran);
    let state = |v: &Value, path: &str| v["files"].as_array().unwrap().iter().find(|f| f["path"] == path).unwrap_or_else(|| panic!("{path}: {v}"))["state"].as_str().unwrap().to_string();
    assert_eq!((state(&receipt, "src/a.rs"), state(&receipt, "src/b.rs"), state(&receipt, "notes.md")), ("checked".into(), "unchecked".into(), "no_code".into()), "{receipt}");
    assert_eq!(receipt["said"], "1 check ran. 1 changed file wasn't used by any check.");
    let files = a.ok("GET", &format!("{P}/ci/runs/{run}/files"), None).await;
    assert_eq!((&files["read"], &files["absent"]), (&json!(["src/a.rs"]), &json!(["src/a.toml", "target"])), "{files}");

    // The same a.rs, another b.rs: nothing it used differs.
    let a2 = json!({ "content": "a2\n" });
    let (ran, k, receipt) = ci_of(&a, &r, &runner, json!({ "src/a.rs": a2, "src/b.rs": { "content": "b3\n" } })).await;
    let d = k.decision.as_ref().unwrap();
    assert_eq!((ran, k.status, d.kind, d.used, d.from_run), (false, CheckStatus::Success, DecisionKind::Reused, Some(1), Some(run)), "{d:?}");
    assert!(d.reason.starts_with("still valid: none of the 1 files it uses changed"), "{}", d.reason);
    assert_eq!((receipt["checks"][0]["how"].as_str(), receipt["checks"][0]["passed"]["run"].as_u64()), (Some("still_valid"), Some(run)), "{receipt}");

    // One it looked for appeared; a file it read changed.
    for (files, why) in [
        (json!({ "src/a.rs": a2, "src/a.toml": { "content": "t\n" } }), "src/a.toml was added, which it looked for"),
        (json!({ "src/a.rs": { "content": "a4\n" } }), "src/a.rs changed"),
    ] {
        let (ran, k, _) = ci_of(&a, &r, &runner, files).await;
        assert!(ran && k.decision.as_ref().unwrap().reason.contains(why), "{why}: {k:?}");
    }

    // What decides a landing takes only a landing's pass.
    let settings = a.code.settings(&r).await;
    let at = |cs| {
        let (a, r, settings) = (&a, &r, &settings);
        async move { a.code.test_at(r, settings, &cs, None, None, queue_stage(base, true)).await.unwrap().checks.remove(0).decision.unwrap() }
    };
    assert_eq!(at(base).await.kind, DecisionKind::Run);
    let next = land_files(&a, &r, json!({ "src/b.rs": { "content": "b5\n" } })).await;
    let d = at(next).await;
    assert_eq!((d.kind, d.stage.as_deref()), (DecisionKind::Reused, Some("queue")), "{d:?}");
}

/// docs/code/proofs.md, "The estimate": of the default branch's landings, the ones that changed
/// something a check's last pass used, or its roll.toml; a check never seen passing isn't
/// guessed at. Before main declares any, a change's own passes answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_estimate_counts_the_landings_that_needed_each_check() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_runs.audit_one_in = 0);
    a.repo("acme", "api").await;
    a.code.set_runner(runner.clone());
    let estimate = || async { a.ok("GET", &format!("{P}/ci/estimate"), None).await };
    let none = estimate().await;
    assert_eq!((none["landings"].as_u64(), none["checks"].as_array().map(Vec::len)), (Some(0), Some(0)), "{none}");

    let r = a.code.find_repo("acme", "api").unwrap();
    land_files(&a, &r, json!({ "src/a.rs": { "content": "a\n" }, "src/b.rs": { "content": "b\n" } })).await;
    land_files(&a, &r, json!({ "src/b.rs": { "content": "b2\n" } })).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    *runner.uses.lock() = used(&["src/a.rs"], &["src/a.toml"]);
    assert!(ci_of(&a, &r, &runner, json!({ "roll.toml": { "content": toml("") } })).await.0);
    // On the change that adds it, against what landed before: only the first landing touched a.rs.
    let v = estimate().await;
    assert_eq!((v["declares"].as_bool(), v["landings"].as_u64(), v["every"]["runs"].as_u64(), v["needed"]["runs"].as_u64()), (Some(false), Some(2), Some(2), Some(1)), "{v}");

    land_files(&a, &r, json!({ "roll.toml": { "content": format!("{}\n[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n", toml("")) } })).await;
    land_files(&a, &r, json!({ "src/a.toml": { "content": "t\n" } })).await;
    land_files(&a, &r, json!({ "src/b.rs": { "content": "b3\n" } })).await;
    let v = estimate().await;
    let of = |name: &str| v["checks"].as_array().unwrap().iter().find(|k| k["name"] == name).unwrap_or_else(|| panic!("{name}: {v}")).clone();
    let (ci, lint) = (of("ci"), of("lint"));
    // a.rs, roll.toml and the a.toml it looked for: three of five.
    assert_eq!((v["landings"].as_u64(), ci["known"].as_bool(), ci["needed"].as_u64(), lint["known"].as_bool()), (Some(5), Some(true), Some(3), Some(false)), "{v}");
    assert_eq!((v["every"]["runs"].as_u64(), v["needed"]["runs"].as_u64()), (Some(5), Some(3)), "only what's known counts: {v}");
}

/// docs/code/proofs.md: a run that used the network proves nothing, and one of roll's own answers
/// that turns out wrong is counted, free, and ends every pass of the check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_that_used_the_network_never_stands_and_a_wrong_answer_is_counted() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_runs.audit_one_in = 1);
    a.repo("acme", "api").await;
    a.code.set_runner(runner.clone());
    let r = a.code.find_repo("acme", "api").unwrap();
    land_files(&a, &r, json!({ "roll.toml": { "content": toml("") }, "a": { "content": "a\n" } })).await;
    let r = a.code.find_repo("acme", "api").unwrap();

    *runner.uses.lock() = used(&["a"], &[]).map(|u| ci_watch::Report { network: vec!["1.2.3.4:443".into()], ..u });
    assert!(ci_of(&a, &r, &runner, json!({ "n1": { "content": "1\n" } })).await.0);
    let (ran, k, receipt) = ci_of(&a, &r, &runner, json!({ "n2": { "content": "2\n" } })).await;
    assert!(ran && k.decision.as_ref().unwrap().reason.contains("it used the network (1.2.3.4:443)"), "{k:?}");
    assert!(receipt["checks"][0]["always_runs"].as_str().unwrap().contains("setup"), "{receipt}");

    // It says it uses only `a`, and fails on `bad-ci`, which it never said it read.
    *runner.uses.lock() = used(&["a"], &[]);
    assert!(ci_of(&a, &r, &runner, json!({ "n3": { "content": "3\n" } })).await.0);
    let (ran, k, receipt) = ci_of(&a, &r, &runner, json!({ "bad-ci": { "content": "x\n" } })).await;
    assert!(ran && k.status == CheckStatus::Failure && k.decision.as_ref().unwrap().audit, "{k:?}");
    assert_eq!((receipt["audits"]["checked"].as_u64(), receipt["audits"]["wrong"].as_u64()), (Some(1), Some(1)), "{receipt}");
    let (_, k, _) = ci_of(&a, &r, &runner, json!({ "n4": { "content": "4\n" } })).await;
    assert!(!k.decision.as_ref().unwrap().audit, "no pass is left to stand: {k:?}");
}

/// roll CI: a batch holding a fork's change (approved to run) neither reads nor keeps a pass or
/// history: a landing pass for the very same tree doesn't stand for its run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_holding_a_forks_change_reads_and_writes_no_pass_or_history() {
    let runner = Arc::new(QueueRunner::default());
    let a = queue_app("", runner.clone()).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let input = json!({ "title": "from a fork", "message": "fork", "files": { "f.txt": { "content": "f\n" } } });
    let fork = a.code.create_change_as(&r, &Caller::Admin, &input, None, false).await.unwrap();
    a.ok("POST", &format!("/v1/code/changes/{}/approve-run", fork.id), None).await;
    let ours = change(&a, "ours", json!({ "o.txt": { "content": "o\n" } })).await;
    a.ok("POST", &format!("/v1/code/changes/{}/enqueue", fork.id), Some(json!({ "lane": "normal" }))).await;
    enqueue(&a, &ours, "normal").await;
    a.code.start_queues().unwrap();
    a.wait_change(&fork.id, "landed").await;
    a.wait_change(&id(&ours), "landed").await;
    let rows: i64 = a.code.db.sql().query_row("SELECT COUNT(*) FROM ci_results WHERE repo_id = ?", [r.id.as_str()], |row| row.get(0)).unwrap();
    let ci = a.ok("GET", &format!("{P}/ci"), None).await;
    assert_eq!((rows, ci["checks"].as_array().unwrap().len()), (0, 0), "no pass, no history: {ci}");

    // A landing pass of the head stands for a trusted run of it, never an untrusted one.
    let head = a.code.head(&r).unwrap().unwrap();
    let settings = a.code.settings(&r).await;
    a.code.test_at(&r, &settings, &head, None, None, code_control::queue::Under::main()).await.unwrap();
    let before = runner.runs.load(Ordering::SeqCst);
    let k = a.code.test_at(&r, &settings, &head, None, None, queue_stage(head, false)).await.unwrap().checks.remove(0);
    assert_eq!((k.decision.as_ref().map(|d| d.kind), runner.runs.load(Ordering::SeqCst)), (Some(DecisionKind::Run), before + 1));

    // Flaky by its history, an untrusted run's failure isn't retried, and writes no history.
    a.code.db.update_ci_stats(&r.id, "ci", |s| {
        s.runs = 40;
        s.failures = 8;
        s.landing.failures = 8;
        s.landing.flakes = 3;
    }).unwrap();
    let stats = || a.code.ci_view(&r, &settings).unwrap()["checks"].clone();
    let history = stats();
    runner.flaky.store(1, Ordering::SeqCst);
    let before = runner.runs.load(Ordering::SeqCst);
    let k = a.code.test_at(&r, &settings, &head, None, None, queue_stage(head, false)).await.unwrap().checks.remove(0);
    assert_eq!((k.status, k.decision.as_ref().is_some_and(|d| d.retried), runner.runs.load(Ordering::SeqCst)), (CheckStatus::Failure, false, before + 1));
    assert_eq!(stats(), history, "no history written");
}

/// roll CI: the default branch skips a check only when its inputs are those of its last pass
/// there, never those of a run that failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_main_skip_never_skips_a_check_that_last_failed_on_main() {
    let runner = Arc::new(QueueRunner::default());
    let (a, r, m1) = plain(runner.clone(), json!({ "roll.toml": { "content": toml("paths = [\"src/**\"]\n") }, "src/a.rs": { "content": "a\n" } })).await;
    let settings = a.code.settings(&r).await;
    let main = code_control::queue::Under::main();
    assert_eq!(a.code.test_at(&r, &settings, &m1, None, None, main).await.unwrap().checks[0].status, CheckStatus::Success);
    let m2 = land_files(&a, &r, json!({ "src/bad-ci": { "content": "x\n" } })).await;
    assert_eq!(a.code.test_at(&r, &settings, &m2, None, None, main).await.unwrap().checks[0].status, CheckStatus::Failure);
    // Nothing under src/ changed since the failure: it still runs (and still fails).
    let m3 = land_files(&a, &r, json!({ "docs/a.md": { "content": "docs\n" } })).await;
    let before = runner.runs.load(Ordering::SeqCst);
    let k = a.code.test_at(&r, &settings, &m3, None, None, main).await.unwrap().checks.remove(0);
    assert_eq!((k.status, k.decision.as_ref().map(|d| d.kind)), (CheckStatus::Failure, Some(DecisionKind::Run)));
    assert_eq!(runner.runs.load(Ordering::SeqCst), before + 1);
}

/// roll CI: a base run that times out excuses nothing and accuses nothing either: it can't say
/// whether the tip's failure is the batch's, so nobody is ejected and the batch is retried as
/// roll's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_base_run_that_times_out_excuses_no_tip_failure() {
    let runner = Arc::new(QueueRunner::default());
    let files = json!({ "roll.toml": { "content": toml("[queue]\ntimeout = 1\n") }, "slow-plan": { "content": "x\n" }, "bad-ci": { "content": "x\n" } });
    let (a, r, _) = plain(runner, files).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    // The tip plans quickly and fails `ci` for real; the base (still slow to plan) times out.
    let x = change(&a, "fast but red", json!({ "slow-plan": { "delete": true } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    let q = wait_queue(&a, "the batch to be retried as roll's", |q| q["state"] == "retrying").await;
    assert!(q["trouble"]["why"].as_str().unwrap().contains("ran out"), "{q}");
    let x = a.ok("GET", &format!("/v1/code/changes/{}", id(&x)), None).await;
    assert_eq!(x["state"], "queued", "nobody ejected: {x}");
    assert!(a.code.store.read_file(&r.id, &a.code.head(&r).unwrap().unwrap(), "slow-plan").await.unwrap().is_some(), "nothing landed");
}

const TWO: &str = "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n[checks.test]\nimage = \"busybox\"\nrun = \"true\"\n";

/// roll CI: what a batch must pass is the default branch's, not the tip's: a change dropping
/// `[checks.test]` can't carry another change's deferred `test` past the queue untested (it runs
/// for that change first); a change that removes a check lands, and the batch says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_must_pass_the_default_branchs_checks_unless_it_removes_one_itself() {
    let (runner, gate) = QueueRunner::gated();
    gate.add_permits(1000);
    let (a, _, _) = plain(runner.clone(), json!({ "roll.toml": { "content": format!("{TWO}[ci]\nselect = \"auto\"\n") } })).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    a.code.db.update_ci_stats(&r.id, "test", |s| {
        s.runs = 200;
        s.failures = 1;
        s.prefixes.insert("a.txt".into(), [40, 0]);
    }).unwrap();
    let ca = a.code.change_or_404(&id(&change(&a, "A", json!({ "a.txt": { "content": "a\n" } })).await)).unwrap();
    check_change_head(&a, &r, &runner, &ca).await;
    let owed = a.code.change_or_404(&ca.id).unwrap().checks.into_iter().find(|k| k.name == "test").unwrap();
    assert_eq!(owed.decision.as_ref().map(|d| d.kind), Some(DecisionKind::Deferred));
    let cb = change(&a, "B drops test", json!({ "roll.toml": { "content": "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n[ci]\nselect = \"auto\"\n" } })).await;
    enqueue(&a, &json!({ "id": ca.id }), "normal").await;
    enqueue(&a, &cb, "normal").await;
    runner.names.lock().clear();
    a.code.start_queues().unwrap();
    // A's deferred `test` runs for A (on its own head, the batch no longer declaring it); then
    // B's removal counts and both land.
    a.wait_change(&ca.id, "landed").await;
    a.wait_change(&id(&cb), "landed").await;
    assert!(runner.names.lock().iter().any(|n| n == "test"), "A's test ran before it landed");

    // On its own, a change removing `test` lands; while its batch tests, it says why. (B took
    // `test` out above: an admin puts it back first.)
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "test again", "files": { "roll.toml": { "content": TWO } }, "bypass": true }))).await;
    let c = change(&a, "C removes test", json!({ "roll.toml": { "content": "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n" } })).await;
    let held = gate.forget_permits(usize::MAX >> 4);
    enqueue(&a, &c, "normal").await;
    let q = wait_queue(&a, "the removal shown", |q| q["batch"]["checks"].as_array().is_some_and(|k| k.iter().any(|k| k["name"] == "test" && k["decision"]["kind"] == "removed"))).await;
    let test = q["batch"]["checks"].as_array().unwrap().iter().find(|k| k["name"] == "test").unwrap().clone();
    assert!(test["summary"].as_str().unwrap().starts_with(&format!("removed by change #{}", c["number"])), "{test}");
    gate.add_permits(held + 1000);
    a.wait_change(&id(&c), "landed").await;
}

/// roll CI: a base whose check roll couldn't run (its runner failed) can't say whether the tip's
/// failure is the batch's: it excuses and accuses nothing. Nobody is ejected; the batch is retried
/// as roll's, and the base is asked again each time (an errored run is never kept as an answer).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_base_whose_check_couldnt_run_excuses_nothing() {
    let runner = Arc::new(QueueRunner::default());
    let files = json!({ "roll.toml": { "content": toml("") }, "runner-broken": { "content": "x\n" }, "bad-ci": { "content": "x\n" } });
    let (a, _, _) = plain(runner.clone(), files).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    let x = change(&a, "runs, and fails", json!({ "runner-broken": { "delete": true } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    let q = wait_queue(&a, "the batch to be retried as roll's", |q| q["state"] == "retrying").await;
    assert!(q["trouble"]["said"].as_str().unwrap().contains("couldn't run ci"), "{q}");
    let x = a.ok("GET", &format!("/v1/code/changes/{}", id(&x)), None).await;
    assert_eq!(x["state"], "queued", "nobody ejected for roll's failure: {x}");
}

/// roll CI: the default branch's check uses an image that's gone upstream. The runner says the
/// tree's table can't run (`Spec`, about the image), but a change that only edits another field
/// has the image exactly as the default branch does: roll's to retry, and it isn't ejected. The
/// change that repairs the image lands (a check that passes on the tip needs no base), and the
/// waiting one lands after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vanished_image_ejects_nobody_and_its_fix_lands() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_retry = code_control::ci::Retry { first: Duration::from_millis(50), attempts: 2, probe: Duration::from_millis(200) });
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") }, "unrunnable": { "content": "image\n" } } }))).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    a.code.set_runner(runner.clone());
    a.code.start_queues().unwrap();
    let other = change(&a, "a longer timeout", json!({ "roll.toml": { "content": toml("timeout = 60\n") } })).await;
    enqueue(&a, &other, "normal").await;
    let q = wait_queue(&a, "the queue to stall on roll's side", |q| q["state"] == "stalled").await;
    assert_eq!(q["trouble"]["changes"].as_array().map(|c| c.len()), Some(1), "{q}");
    let c = a.ok("GET", &format!("/v1/code/changes/{}", id(&other)), None).await;
    assert_eq!(c["state"], "queued", "not ejected for an image it didn't touch: {c}");

    let fix = change(&a, "an image that exists", json!({ "roll.toml": { "content": "[checks.ci]\nimage = \"busybox:1.37\"\nrun = \"true\"\n" }, "unrunnable": { "delete": true } })).await;
    enqueue(&a, &fix, "urgent").await;
    a.wait_change(&id(&fix), "landed").await;
    a.wait_change(&id(&other), "landed").await;
    wait_queue(&a, "the trouble to be over once the batch landed", |q| q["trouble"].is_null()).await;
}

/// roll CI: the retry bound ends even when the batch's tip runs fine and only a bisecting step
/// can't: the trouble lasts until a batch lands or ejects someone (a run of the tip doesn't end
/// it), the batch is halved down to the change it's about, and that change, whose check runs on
/// the default branch, is ejected saying so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bisect_step_roll_cant_run_ends_at_its_change() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_retry = code_control::ci::Retry { first: Duration::from_millis(50), attempts: 2, probe: Duration::from_millis(200) });
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") } } }))).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    a.code.set_runner(runner.clone());
    // The first change's tree can't be run by roll's runner; the second's tree fails ci.
    let m1 = change(&a, "breaks the runner", json!({ "runner-broken": { "content": "x\n" } })).await;
    enqueue(&a, &m1, "normal").await;
    let m2 = change(&a, "fails ci", json!({ "runner-fixed": { "content": "x\n" }, "bad-ci": { "content": "x\n" } })).await;
    enqueue(&a, &m2, "normal").await;
    a.code.start_queues().unwrap();
    let m1 = a.wait_change(&id(&m1), "open").await;
    assert_eq!(m1["queue"]["error"], "roll couldn't run ci on this change, while it runs on main", "{m1}");
    let m2 = a.wait_change(&id(&m2), "open").await;
    assert_eq!(m2["queue"]["error"], "failed the queue's checks: ci", "its own real failure: {m2}");
}

/// roll CI: a failure that belongs to one change's tree but that the runner calls roll's (a
/// registry host it misspelled fails like an outage) doesn't hold everyone: the batch is halved
/// until it's alone, the changes before it land, and since its check runs on the default branch
/// it's ejected saying so. (When the check can't run on the default branch either, the queue
/// stalls instead: `the_tree_answers_for_what_cant_run_and_roll_for_its_own_failures`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mislabelled_tree_failure_is_isolated_and_the_others_land() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_retry = code_control::ci::Retry { first: Duration::from_millis(50), attempts: 2, probe: Duration::from_millis(200) });
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") } } }))).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    a.code.set_runner(runner.clone());
    let g1 = change(&a, "one", json!({ "one": { "content": "1\n" } })).await;
    enqueue(&a, &g1, "normal").await;
    let g2 = change(&a, "two", json!({ "two": { "content": "2\n" } })).await;
    enqueue(&a, &g2, "normal").await;
    let bad = change(&a, "roll can't run its tree", json!({ "runner-broken": { "content": "x\n" } })).await;
    enqueue(&a, &bad, "normal").await;
    a.code.start_queues().unwrap();
    a.wait_change(&id(&g1), "landed").await;
    a.wait_change(&id(&g2), "landed").await;
    let bad = a.wait_change(&id(&bad), "open").await;
    assert_eq!(bad["queue"]["error"], "roll couldn't run ci on this change, while it runs on main", "{bad}");
    assert!(bad["queue"]["output"].as_str().unwrap().contains("couldn't pull the image"), "{bad}");
    wait_queue(&a, "the trouble to be over", |q| q["trouble"].is_null() && q["state"] == "idle").await;
}

/// roll CI: a check a batch member owes (deferred from its head, run there by the queue) that
/// roll couldn't run is retried as roll's, never ejecting the change; once it runs and fails, the
/// change is ejected for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owed_check_roll_couldnt_run_is_retried_not_ejected() {
    let runner = Arc::new(QueueRunner::default());
    let (a, _, _) = plain(runner.clone(), json!({ "roll.toml": { "content": format!("{TWO}[ci]\nselect = \"auto\"\n") } })).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    a.code.db.update_ci_stats(&r.id, "test", |s| {
        s.runs = 200;
        s.failures = 1;
        s.prefixes.insert("a.txt".into(), [40, 0]);
        s.prefixes.insert("bad-test".into(), [40, 0]);
    }).unwrap();
    let remover = change(&a, "B drops test", json!({ "roll.toml": { "content": "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n[ci]\nselect = \"auto\"\n" } })).await;
    let ca = a.code.change_or_404(&id(&change(&a, "A", json!({ "a.txt": { "content": "a\n" }, "bad-test": { "content": "x\n" } })).await)).unwrap();
    check_change_head(&a, &r, &runner, &ca).await;
    enqueue(&a, &remover, "normal").await;
    enqueue(&a, &json!({ "id": ca.id }), "normal").await;
    runner.broken.store(true, Ordering::SeqCst);
    a.code.start_queues().unwrap();
    let q = wait_queue(&a, "the owed run retried as roll's", |q| q["state"] == "retrying").await;
    assert_eq!(q["trouble"]["check"], "test", "{q}");
    let c = a.ok("GET", &format!("/v1/code/changes/{}", ca.id), None).await;
    assert_eq!(c["state"], "queued", "not ejected for roll's failure: {c}");
    runner.broken.store(false, Ordering::SeqCst);
    let ejected = a.wait_change(&ca.id, "open").await;
    assert!(ejected["queue"]["error"].as_str().unwrap().contains("(test)"), "{ejected}");
    a.wait_change(&id(&remover), "landed").await;
}

/// roll CI: with no runner there's nothing to run, but no change lands settings that would hold
/// the queue: the tip's roll.toml is still read as the default branch's will be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_runner_the_tips_settings_are_still_checked() {
    let a = app(None);
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") } } }))).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    a.code.start_queues().unwrap();
    let z = change(&a, "batch_size 0", json!({ "roll.toml": { "content": toml("[queue]\nbatch_size = 0\n") } })).await;
    enqueue(&a, &z, "normal").await;
    let z = a.wait_change(&id(&z), "open").await;
    assert!(z["queue"]["output"].as_str().unwrap().contains("would hold the merge queue once it lands"), "{z}");
    let y = change(&a, "fine", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &y, "normal").await;
    a.wait_change(&id(&y), "landed").await;
}

/// roll CI: removing checks. A check listed in `[queue] checks` can't be removed by the change
/// that removes it (it's delisted first, on its own); once only declared, a trusted change may
/// remove it; deleting roll.toml removes every check, and the queue then tests nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listed_checks_are_delisted_first_and_declared_ones_removable() {
    let runner = Arc::new(QueueRunner::default());
    let lint = "[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n";
    let a = queue_app(&format!("{lint}[queue]\nchecks = [\"ci\"]\n"), runner.clone()).await;
    a.code.start_queues().unwrap();
    let ci_only_listed = format!("{lint}[queue]\nchecks = [\"lint\"]\n");
    let x = change(&a, "drops a listed check", json!({ "roll.toml": { "content": ci_only_listed } })).await;
    enqueue(&a, &x, "normal").await;
    let x = a.wait_change(&id(&x), "open").await;
    assert_eq!(x["queue"]["error"], "failed the queue's checks: ci", "{x}");
    assert!(x["queue"]["output"].as_str().unwrap().contains("listed as required"), "{x}");

    let delist = change(&a, "delists ci", json!({ "roll.toml": { "content": toml(lint) } })).await;
    enqueue(&a, &delist, "normal").await;
    a.wait_change(&id(&delist), "landed").await;
    let drop = change(&a, "drops ci", json!({ "roll.toml": { "content": lint } })).await;
    enqueue(&a, &drop, "normal").await;
    a.wait_change(&id(&drop), "landed").await;

    let gone = change(&a, "no roll.toml", json!({ "roll.toml": { "delete": true } })).await;
    enqueue(&a, &gone, "normal").await;
    a.wait_change(&id(&gone), "landed").await;
    let runs = runner.runs.load(Ordering::SeqCst);
    let after = change(&a, "after it", json!({ "z": { "content": "z\n" } })).await;
    enqueue(&a, &after, "normal").await;
    a.wait_change(&id(&after), "landed").await;
    assert_eq!(runner.runs.load(Ordering::SeqCst), runs, "nothing declared: nothing to test");
}

/// roll CI: while the default branch's roll.toml can't be used, the merge queue holds (each
/// waiting change says why) instead of testing against defaults; a readable head resumes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_settings_hold_the_queue_until_a_readable_head() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let x = change(&a, "waits", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "broken", "files": { "roll.toml": { "content": "[checks.ci\n" } }, "bypass": true }))).await;
    a.code.start_queues().unwrap();
    wait_queue(&a, "the queue to hold", |q| q["state"] == "held").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", id(&x)), None).await;
    assert_eq!(c["state"], "queued", "{c}");
    assert!(c["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == "settings"), "{c}");
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "fixed", "files": { "roll.toml": { "content": toml("") } }, "bypass": true }))).await;
    a.wait_change(&id(&x), "landed").await;
}

/// roll CI: a bisecting step of a broken default branch that times out names no culprit, so
/// nothing innocent is reverted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_culprit_step_that_times_out_names_no_culprit() {
    let runner = Arc::new(QueueRunner::default());
    let (a, r, green) = plain(runner, json!({ "roll.toml": { "content": toml("[queue]\ntimeout = 1\n") } })).await;
    a.code.db.set_last_green(&r.id, &code_control::cs_id(&green)).unwrap();
    land_files(&a, &r, json!({ "slow-plan": { "content": "x\n" } })).await;
    let bad = land_files(&a, &r, json!({ "bad/x": { "content": "x\n" } })).await;
    let failing: std::collections::BTreeSet<String> = ["ci".to_string()].into();
    assert_eq!(a.code.find_culprit(&r, &bad, &failing).await.unwrap(), None, "the slow step decides nothing");
}

/// roll CI: when the change removing a check comes first in a batch and a later one deferred
/// that check, the check still runs for the deferring change (on its own head); failing, that
/// change is ejected with a message naming the remover, and the remover lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deferred_check_runs_even_when_its_remover_comes_first() {
    let runner = Arc::new(QueueRunner::default());
    let (a, _, _) = plain(runner.clone(), json!({ "roll.toml": { "content": format!("{TWO}[ci]\nselect = \"auto\"\n") } })).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    a.code.db.update_ci_stats(&r.id, "test", |s| {
        s.runs = 200;
        s.failures = 1;
        s.prefixes.insert("a.txt".into(), [40, 0]);
        s.prefixes.insert("bad-test".into(), [40, 0]);
    }).unwrap();
    let remover = change(&a, "B drops test", json!({ "roll.toml": { "content": "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n[ci]\nselect = \"auto\"\n" } })).await;
    let ca = a.code.change_or_404(&id(&change(&a, "A", json!({ "a.txt": { "content": "a\n" }, "bad-test": { "content": "x\n" } })).await)).unwrap();
    check_change_head(&a, &r, &runner, &ca).await;
    assert_eq!(a.code.change_or_404(&ca.id).unwrap().checks.iter().find(|k| k.name == "test").and_then(|k| k.decision.as_ref()).map(|d| d.kind), Some(DecisionKind::Deferred));
    enqueue(&a, &remover, "normal").await;
    enqueue(&a, &json!({ "id": ca.id }), "normal").await;
    runner.names.lock().clear();
    a.code.start_queues().unwrap();
    let ejected = a.wait_change(&ca.id, "open").await;
    let why = ejected["queue"]["error"].as_str().unwrap();
    assert!(why.contains("(test)") && why.contains(&format!("change #{} removed them", remover["number"])), "{why}");
    assert!(runner.names.lock().iter().any(|n| n == "test"), "the deferred check ran");
    a.wait_change(&id(&remover), "landed").await;
}

/// roll CI: no change can hold the queue. Making `roll.toml` executable is still a readable
/// `roll.toml` (the queue keeps working after it lands); a change whose `roll.toml` the
/// default branch's settings couldn't use is ejected at the queue with why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_change_can_hold_the_queue() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let x = change(&a, "chmod +x roll.toml", json!({ "roll.toml": { "content": toml(""), "mode": "100755" } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    a.wait_change(&id(&x), "landed").await;
    assert_eq!(a.code.settings(&r).await.error, None, "an executable roll.toml is readable");
    let y = change(&a, "after it", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &y, "normal").await;
    a.wait_change(&id(&y), "landed").await;

    // The runner plans this one, but the queue's settings can't take it.
    let z = change(&a, "batch_size 0", json!({ "roll.toml": { "content": toml("[queue]\nbatch_size = 0\n") } })).await;
    enqueue(&a, &z, "normal").await;
    let z = a.wait_change(&id(&z), "open").await;
    assert_eq!(z["queue"]["error"], "failed the queue's checks: roll.toml", "{z}");
    assert!(z["queue"]["output"].as_str().unwrap().contains("would hold the merge queue once it lands"), "{z}");
    wait_queue(&a, "the queue to go back to idle, not held", |q| q["state"] == "idle").await;
}

/// roll CI: a check that can't run because of its tree's own roll.toml (an image that doesn't
/// exist) fails that change, which is ejected saying so; when roll's runner can't run checks,
/// nothing is ejected or landed: the queue retries, says so (state, each waiting change), stalls
/// visibly past the bound and lands once a run works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tree_answers_for_what_cant_run_and_roll_for_its_own_failures() {
    let runner = Arc::new(QueueRunner::default());
    let a = common::app_with(|c| c.ci_retry = code_control::ci::Retry { first: Duration::from_millis(50), attempts: 2, probe: Duration::from_millis(200) });
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": { "roll.toml": { "content": toml("") } } }))).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    a.code.set_runner(runner.clone());
    a.code.start_queues().unwrap();
    // The runner says the tree's roll.toml made it impossible, and the tree did change the
    // check's table: its own failure.
    let x = change(&a, "asks for a missing image", json!({ "unrunnable": { "content": "x\n" }, "roll.toml": { "content": toml("memory = 99999\n") } })).await;
    enqueue(&a, &x, "normal").await;
    let x = a.wait_change(&id(&x), "open").await;
    assert_eq!(x["queue"]["error"], "failed the queue's checks: ci", "{x}");
    assert!(x["queue"]["output"].as_str().unwrap().contains("this check can't run"), "{x}");

    runner.broken.store(true, Ordering::SeqCst);
    let y = change(&a, "innocent", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &y, "normal").await;
    let q = wait_queue(&a, "the queue to stall", |q| q["state"] == "stalled").await;
    assert!(q["trouble"]["said"].as_str().unwrap().contains("couldn't run ci"), "{q}");
    let c = a.ok("GET", &format!("/v1/code/changes/{}", id(&y)), None).await;
    assert_eq!(c["state"], "queued", "nothing ejected: {c}");
    assert!(c["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == "ci"), "{c}");
    runner.broken.store(false, Ordering::SeqCst);
    a.wait_change(&id(&y), "landed").await;
    wait_queue(&a, "the trouble to be over once the batch landed", |q| q["trouble"].is_null()).await;
}

/// roll CI: a check the queue's timeout cut short never counts as having run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timed_out_check_never_ran() {
    let (runner, _gate) = QueueRunner::gated();
    let a = queue_app("[queue]\ntimeout = 1\n", runner).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let head = a.code.head(&r).unwrap().unwrap();
    let settings = a.code.settings(&r).await;
    let res = a.code.test_at(&r, &settings, &head, None, None, code_control::queue::Under::main()).await.unwrap();
    let k = res.checks.iter().find(|k| k.name == "ci").unwrap();
    assert_eq!(k.status, CheckStatus::Failure);
    assert!(!k.ran() && res.incomplete, "{k:?}");
}

/// roll CI: an external report never stands for a runner check: `source: "runner"` is refused,
/// and an external `skipped` of the same name neither satisfies the required check nor erases
/// what the change deferred.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_external_skipped_neither_satisfies_nor_erases_a_deferral() {
    let runner = Arc::new(QueueRunner::default());
    let (a, _, _) = plain(runner.clone(), json!({ "roll.toml": { "content": format!("{TWO}[ci]\nselect = \"auto\"\n") } })).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    a.code.db.update_ci_stats(&r.id, "test", |s| {
        s.runs = 200;
        s.failures = 1;
        s.prefixes.insert("a.txt".into(), [40, 0]);
    }).unwrap();
    let c = a.code.change_or_404(&id(&change(&a, "A", json!({ "a.txt": { "content": "a\n" } })).await)).unwrap();
    check_change_head(&a, &r, &runner, &c).await;
    // Required from now on (a required check is never deferred, so after A's head deferred it).
    a.ok("PATCH", P, Some(json!({ "required_checks": ["test"] }))).await;
    let path = format!("/v1/code/changes/{}/checks", c.id);
    let (s, _) = a.req("POST", &path, Some(json!({ "name": "test", "status": "success", "source": "runner" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    a.ok("POST", &path, Some(json!({ "name": "test", "status": "skipped" }))).await;
    let c = a.code.change_or_404(&c.id).unwrap();
    let ours = c.check("test").unwrap();
    assert_eq!((ours.source.as_str(), ours.decision.as_ref().map(|d| d.kind)), ("runner", Some(DecisionKind::Deferred)), "{:?}", c.checks);
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/enqueue", c.id), Some(json!({ "lane": "normal" })), None).await;
    assert_ne!(s, StatusCode::ACCEPTED, "{v}");
    assert!(v.to_string().contains("test (skipped)"), "{v}");
}

/// roll CI: the default branch is recorded green only from a whole result with nothing excused:
/// a batch that lands because `ci` also fails on its base leaves no green head behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn green_isnt_recorded_when_something_was_excused() {
    let runner = Arc::new(QueueRunner::default());
    let (a, r, _) = plain(runner, json!({ "roll.toml": { "content": toml("") }, "bad-ci": { "content": "x\n" } })).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    let x = change(&a, "unrelated", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.code.start_queues().unwrap();
    a.wait_change(&id(&x), "landed").await;
    assert_eq!(a.code.db.repo_queue(&r.id).unwrap().last_green, None, "main is still red");
}

fn quick_retry() -> App {
    common::app_with(|c| c.ci_retry = code_control::ci::Retry { first: Duration::from_millis(300), attempts: 2, probe: Duration::from_millis(300) })
}

/// acme/api with `files` on main, the queue policy and `runner`; queues started.
async fn queued_app(a: App, files: Value, runner: Arc<QueueRunner>) -> App {
    a.repo("acme", "api").await;
    a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "init", "files": files }))).await;
    a.ok("PATCH", P, Some(json!({ "land_policy": "queue" }))).await;
    a.code.set_runner(runner);
    a.code.start_queues().unwrap();
    a
}

/// roll CI: the base answers now. A check that passed on the default branch earlier and now
/// fails on every tree (a mutable image tag moved) fails on the base too when it's asked, afresh,
/// so the batch's failure is excused and nobody is ejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_failing_everywhere_now_ejects_nobody() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(app(None), json!({ "roll.toml": { "content": toml("paths = [\"src/**\"]\n") }, "src/a": { "content": "a\n" } }), runner.clone()).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let head = a.code.head(&r).unwrap().unwrap();
    let settings = a.code.settings(&r).await;
    // The default branch passed it (its last pass and a landing pass on these inputs).
    let k = a.code.test_at(&r, &settings, &head, None, None, code_control::queue::Under::main()).await.unwrap();
    assert!(k.failed().is_empty(), "{k:?}");
    runner.all_bad.store(true, Ordering::SeqCst);
    let x = change(&a, "innocent", json!({ "src/b": { "content": "b\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.wait_change(&id(&x), "landed").await;
}

/// roll CI: a path skip only says a tip behaves like its base. On a base that isn't the recorded
/// green, a batch whose checks were all skipped lands but isn't recorded green; the next batch
/// that really fails the check has its failure excused by the base, and isn't ejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skip_on_a_base_that_isnt_green_records_nothing() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(app(None), json!({ "roll.toml": { "content": toml("paths = [\"src/**\"]\n") }, "src/bad-ci": { "content": "x\n" } }), runner).await;
    let docs = change(&a, "docs only", json!({ "README.md": { "content": "# api\n" } })).await;
    enqueue(&a, &docs, "normal").await;
    a.wait_change(&id(&docs), "landed").await;
    assert_eq!(queue(&a).await["last_green"], Value::Null, "a skip on a red base isn't green");
    let fails = change(&a, "touches src", json!({ "src/x": { "content": "x\n" } })).await;
    enqueue(&a, &fails, "normal").await;
    a.wait_change(&id(&fails), "landed").await;
}

/// roll CI: the retry count is the batch's, for its check. A change that sat at the bound and was
/// dequeued leaves nothing to the next: that one gets its own full count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dequeued_changes_count_isnt_the_next_ones() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(quick_retry(), json!({ "roll.toml": { "content": toml("") } }), runner).await;
    let first = change(&a, "can't be run", json!({ "runner-broken": { "content": "x\n" } })).await;
    enqueue(&a, &first, "normal").await;
    let n = first["number"].clone();
    wait_queue(&a, "the first change at the bound", |q| q["trouble"]["changes"] == json!([n]) && q["trouble"]["attempt"] == 2 && q["trouble"]["state"] == "retrying").await;
    a.ok("DELETE", &format!("/v1/code/changes/{}/enqueue", id(&first)), None).await;
    let next = change(&a, "can't be run either", json!({ "runner-broken": { "content": "y\n" } })).await;
    enqueue(&a, &next, "normal").await;
    let n = next["number"].clone();
    let q = wait_queue(&a, "the next change's own trouble", |q| q["trouble"]["changes"] == json!([n])).await;
    assert_eq!((q["trouble"]["attempt"].as_u64(), q["trouble"]["state"].as_str()), (Some(1), Some("retrying")), "{q}");
    let c = a.ok("GET", &format!("/v1/code/changes/{}", id(&next)), None).await;
    assert_eq!(c["state"], "queued", "{c}");
}

/// roll CI: an outage that ends between a change's last attempt and the comparison with the base
/// ejects nobody: the check ran on the base, and then ran on the change too, so it lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_ending_before_the_comparison_ejects_nobody() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(quick_retry(), json!({ "roll.toml": { "content": toml("") } }), runner.clone()).await;
    // Every attempt, up to and past the bound, can't run; then the outage is over.
    runner.fail_runs.store(3, Ordering::SeqCst);
    let x = change(&a, "innocent", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.wait_change(&id(&x), "landed").await;
    assert_eq!(runner.fail_runs.load(Ordering::SeqCst), 0);
}

/// roll CI: a check a change adds that roll can't run (an image too slow to prepare, a registry
/// host misspelled) can't be compared with the default branch, which doesn't declare it: past
/// the bound, the change is ejected saying so, instead of stalling the queue for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_check_roll_cant_run_ejects_its_change() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(quick_retry(), json!({ "roll.toml": { "content": toml("") } }), runner).await;
    let x = change(&a, "adds lint", json!({ "roll.toml": { "content": toml("[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n") }, "runner-broken-lint": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    let x = a.wait_change(&id(&x), "open").await;
    assert!(x["queue"]["error"].as_str().unwrap().contains("which this change adds"), "{x}");
    let y = change(&a, "after it", json!({ "y": { "content": "y\n" } })).await;
    enqueue(&a, &y, "normal").await;
    a.wait_change(&id(&y), "landed").await;
}

/// roll CI: the base's answer lasts only for its batch. A culprit's batch finds the base passing
/// a check; then the check starts failing on every tree (an image tag moved) and the next batch,
/// on the same base, asks it again and has its failure excused: nobody innocent is ejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_base_answer_doesnt_outlive_its_batch() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(app(None), json!({ "roll.toml": { "content": toml("") } }), runner.clone()).await;
    let culprit = change(&a, "breaks ci", json!({ "bad-ci": { "content": "x\n" } })).await;
    enqueue(&a, &culprit, "normal").await;
    let culprit = a.wait_change(&id(&culprit), "open").await;
    assert_eq!(culprit["queue"]["error"], "failed the queue's checks: ci", "{culprit}");
    runner.all_bad.store(true, Ordering::SeqCst);
    let x = change(&a, "innocent", json!({ "x": { "content": "x\n" } })).await;
    enqueue(&a, &x, "normal").await;
    a.wait_change(&id(&x), "landed").await;
}

/// roll CI: in an outage, a lone change whose only checks that can't run are ones it adds (here
/// it renames `ci` to `lint`) isn't ejected for them: the base's own check can't run either, so
/// it's roll's, and the queue stalls; once runs work, the change lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_ejects_nobody_for_a_check_it_adds() {
    let runner = Arc::new(QueueRunner::default());
    let a = queued_app(quick_retry(), json!({ "roll.toml": { "content": toml("") } }), runner.clone()).await;
    runner.broken.store(true, Ordering::SeqCst);
    let x = change(&a, "renames ci to lint", json!({ "roll.toml": { "content": "[checks.lint]\nimage = \"busybox\"\nrun = \"true\"\n" } })).await;
    enqueue(&a, &x, "normal").await;
    wait_queue(&a, "the queue to stall", |q| q["state"] == "stalled").await;
    let c = a.ok("GET", &format!("/v1/code/changes/{}", id(&x)), None).await;
    assert_eq!(c["state"], "queued", "nobody ejected for roll's outage: {c}");
    runner.broken.store(false, Ordering::SeqCst);
    a.wait_change(&id(&x), "landed").await;
}

/// roll CI: an outside report belongs to the change's revision it was made for. A node of the
/// previous release revising the change clears only roll's own rows; a report it left behind is
/// not read for the new revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outside_report_of_an_older_revision_isnt_read() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let x = change(&a, "x", json!({ "x": { "content": "x\n" } })).await;
    let c = a.code.change_or_404(&id(&x)).unwrap();
    a.code.report_check(&c, &json!({ "name": "lint", "status": "success" })).unwrap();
    assert!(a.code.db.checks(&c.id).unwrap().iter().any(|k| k.name == "lint" && k.source == "external"));
    // What an old node's revise does: the revision moves, `check_reports` isn't touched.
    a.code.db.sql().execute("UPDATE changes SET revision = revision + 1 WHERE id = ?", [c.id.as_str()]).unwrap();
    assert!(a.code.db.checks(&c.id).unwrap().iter().all(|k| k.name != "lint"), "a report of an older revision counts for nothing");
}

/// docs/code/bots.md §4.3: a change with a changeset a bot wrote holds (`bot_authored`) until a
/// person with write access approves it at its current revision. The bot can't approve or land it
/// itself, and a new revision by the bot needs approving again.
#[tokio::test]
async fn a_bots_change_needs_a_persons_approval() {
    let a = app(Some("root"));
    let root = Some("root");
    a.code.create_user_owner("ana", "Ana").unwrap().unwrap();
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "ana", "name": "web" })), root).await;
    a.req("POST", "/v1/code/repos/ana/web/land", Some(json!({ "message": "init", "files": { "a.txt": { "content": "a\n" } } })), root).await;
    a.bot("ana", "rev", &["ana/web"], root).await;
    let token = |name: &'static str| {
        let a = &a;
        async move { a.req("POST", "/v1/code/owners/ana/tokens", Some(json!({ "name": name })), root).await.1["token"].as_str().unwrap().to_string() }
    };
    let (ana, bot) = (token("laptop").await, token("agent:rev").await);
    let kinds = |v: &Value| v["blockers"].as_array().unwrap().iter().map(|b| b["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (s, c) = a.req("POST", "/v1/code/repos/ana/web/changes", Some(json!({ "title": "fix", "message": "fix", "files": { "a.txt": { "content": "b\n" } } })), Some(&bot)).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let path = format!("/v1/code/changes/{}", c["id"].as_str().unwrap());
    let c = a.req("GET", &path, None, Some(&ana)).await.1;
    assert_eq!(kinds(&c), ["bot_authored"], "{c}");
    assert!(c["blockers"][0]["message"].as_str().unwrap().starts_with("Written by @rev"), "{c}");
    // The bot neither approves nor lands.
    let (s, v) = a.req("POST", &format!("{path}/reviews"), Some(json!({ "verdict": "approve" })), Some(&bot)).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("bot_approve")), "{v}");
    let (s, v) = a.req("POST", &format!("{path}/land"), Some(json!({})), Some(&bot)).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("bot_land")), "{v}");
    assert_ne!(a.req("POST", &format!("{path}/land"), Some(json!({})), Some(&ana)).await.0, StatusCode::OK, "held until a person approves");
    // Ana approves: it may land. A new revision by the bot needs her again.
    assert_eq!(a.req("POST", &format!("{path}/reviews"), Some(json!({ "verdict": "approve" })), Some(&ana)).await.0, StatusCode::CREATED);
    assert!(kinds(&a.req("GET", &path, None, Some(&ana)).await.1).is_empty());
    let (s, v) = a.req("POST", &format!("{path}/revise"), Some(json!({ "message": "fix v2", "files": { "a.txt": { "content": "c\n" } } })), Some(&bot)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(kinds(&a.req("GET", &path, None, Some(&ana)).await.1), ["bot_authored"]);
    assert_eq!(a.req("POST", &format!("{path}/reviews"), Some(json!({ "verdict": "approve" })), Some(&ana)).await.0, StatusCode::CREATED);
    let (s, v) = a.req("POST", &format!("{path}/land"), Some(json!({})), Some(&ana)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

/// docs/code/proofs.md, "Green": the default branch's newest commit where everything passed. It
/// moves forward only, with an event, git serves it, and new work starts there while main is broken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn green_follows_main_and_work_starts_there_while_it_is_broken() {
    let a = queue_app("", Arc::new(QueueRunner::default())).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    let mut events = a.code.subscribe();
    a.code.start_queues().unwrap();
    let start = a.ok("GET", &format!("{P}/green"), None).await;
    assert_eq!((&start["green"], start["start"]["changeset"].as_str()), (&Value::Null, start["head"]["changeset"].as_str()), "{start}");
    let mut landed = Vec::new();
    for n in ["one", "two"] {
        let c = change(&a, n, json!({ n: { "content": "x\n" } })).await;
        enqueue(&a, &c, "normal").await;
        drained(&a).await;
        landed.push(a.code.head(&r).unwrap().unwrap());
    }
    let ids: Vec<String> = landed.iter().map(code_control::cs_id).collect();
    // A run of the older head that ends late takes nothing back.
    a.code.set_green(&r, &landed[0]).unwrap();
    let moved: Vec<Value> = std::iter::from_fn(|| events.try_recv().ok()).filter(|e| e.kind == "green").map(|e| e.data).collect();
    assert_eq!(moved.iter().map(|d| (d["changeset"].as_str().unwrap(), d["was"].as_str())).collect::<Vec<_>>(), [(ids[0].as_str(), None), (ids[1].as_str(), Some(ids[0].as_str()))]);

    // Two landings nobody tested, and main breaks.
    for f in ["three", "four"] {
        a.ok("POST", &format!("{P}/land"), Some(json!({ "message": f, "files": { f: { "content": "x\n" } }, "bypass": true }))).await;
    }
    let head = a.code.head(&r).unwrap().unwrap();
    let v = a.ok("GET", &format!("{P}/green"), None).await;
    assert_eq!((v["green"]["changeset"].as_str(), v["behind"].as_u64(), v["start"]["changeset"].as_str()), (Some(ids[1].as_str()), Some(2), Some(code_control::cs_id(&head).as_str())), "{v}");
    a.code.report_broken_main(&r, &head, code_control::broken::Source::Runner, &[("ci".into(), None)], None, None).await.unwrap();
    let v = a.ok("GET", &format!("{P}/green"), None).await;
    assert_eq!((v["broken"].as_array().unwrap().len(), v["start"]["changeset"].as_str()), (1, Some(ids[1].as_str())), "{v}");
    let (s, refs) = a.raw("GET", "/git/acme/api.git/info/refs?service=git-upload-pack", None, None).await;
    let line = format!("{} refs/green/main", v["green"]["git"].as_str().unwrap());
    assert!(s == StatusCode::OK && String::from_utf8_lossy(&refs).contains(&line), "{}", String::from_utf8_lossy(&refs));
}

/// `[ci] strict`: a change touching a protected path lands only once every declared check passed
/// on it, on a repo that otherwise lands first and tests after. Pushing it straight there opens a
/// change; other paths, and roll's own revert, aren't held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protected_paths_land_only_once_every_check_passed() {
    let runner = Arc::new(QueueRunner::default());
    let (a, r, _) = plain(runner.clone(), json!({ "roll.toml": { "content": toml("[ci]\nstrict = [\"auth/**\"]\n") }, "auth/a": { "content": "1\n" } })).await;
    let land = |c: &Value| format!("/v1/code/changes/{}/land", c["id"].as_str().unwrap());

    let free = change(&a, "docs", json!({ "docs/a": { "content": "x\n" } })).await;
    a.ok("POST", &land(&free), Some(json!({}))).await;

    let held = change(&a, "login", json!({ "auth/a": { "content": "2\n" } })).await;
    let (s, v) = a.req("POST", &land(&held), Some(json!({})), None).await;
    assert_eq!((s, v["blockers"][0]["kind"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("strict")), "{v}");
    assert!(v["blockers"][0]["message"].as_str().unwrap().contains("ci (not run)"), "{v}");
    // Somebody else's word for the check isn't roll's run of it.
    a.ok("POST", &format!("/v1/code/changes/{}/checks", id(&held)), Some(json!({ "name": "ci", "status": "success" }))).await;
    assert_eq!(a.req("POST", &land(&held), Some(json!({})), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    check_change_head(&a, &r, &runner, &a.code.change_or_404(&id(&held)).unwrap()).await;
    a.ok("POST", &land(&held), Some(json!({}))).await;
    assert_eq!(file(&a, "auth/a").await.as_deref(), Some("2\n"));

    let (s, v) = a.req("POST", &format!("{P}/land"), Some(json!({ "message": "sneak", "files": { "auth/a": { "content": "3\n" } } })), None).await;
    assert_eq!((s, v["blockers"][0]["kind"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("strict")), "{v}");
    // The list itself is protected.
    let (s, _) = a.req("POST", &format!("{P}/land"), Some(json!({ "message": "off", "files": { "roll.toml": { "content": toml("") } } })), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let culprit = a.code.head(&r).unwrap().unwrap();
    let revert = a.code.revert(&r, &culprit, None, "It broke ci.", false).await.unwrap();
    a.code.land_revert(&r, &revert).await.unwrap();
    assert_eq!(file(&a, "auth/a").await.as_deref(), Some("1\n"));
}
