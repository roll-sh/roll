//! roll CI on owners' own machines (docs/code/ci-runners.md), against roll's real routes and
//! link, with a fake runner that speaks the protocol by hand: what a runner gets (only enabled
//! repos' trusted jobs, only the secrets environments it may receive), what it can make roll
//! believe (one result per attempt, never a late one, never output before the log is armed), and
//! what its passes stand for (its own runs' only, void once it's disabled).

mod common;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use code_control::ci::{Job, Stage};
use code_control::ci_runners::{Dispatched, Route, RunnerEnd, RunnerJob};
use code_control::model::{Change, Check, CheckStatus, DecisionKind, RepoRow};
use code_control::{Caller, Code, JobEnd, Ran, Runner, Tree};
use common::App;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const TOML: &str = "[checks.test]\nimage = \"busybox\"\nrun = \"make test\"\npaths = [\"src/**\"]\n";

/// roll's side of a check, as `code-preview`'s runner does it: to the repo's runner when it goes
/// to one, else here ("roll's own runner", counted).
#[derive(Default)]
struct Via {
    here: AtomicUsize,
    secrets: Option<Arc<dyn code_control::SecretEnv>>,
}

async fn table(tree: &Tree<'_>, name: &str) -> toml::Table {
    let text = String::from_utf8_lossy(&tree.read("roll.toml").await.unwrap().unwrap_or_default()).to_string();
    let t: toml::Table = text.parse().unwrap();
    t["checks"][name].as_table().unwrap().clone()
}

#[async_trait]
impl Runner for Via {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        let text = String::from_utf8_lossy(&tree.read("roll.toml").await?.unwrap_or_default()).to_string();
        let t: toml::Table = text.parse()?;
        Ok(t["checks"].as_table().unwrap().keys().map(|n| Check { name: n.clone(), status: CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None }).collect())
    }

    async fn run(&self, repo: &RepoRow, _change: Option<&Change>, tree: &Tree<'_>, check: &Check, log: &code_control::ci::RunLog) -> anyhow::Result<Ran> {
        let t = table(tree, &check.name).await;
        let job = RunnerJob {
            repo,
            cs: tree.cs,
            check: &check.name,
            trusted: tree.trusted,
            environment: t.get("secrets").and_then(|s| s.as_str()),
            image: t["image"].as_str().unwrap(),
            command: t["run"].as_str().unwrap(),
            env: vec![("CI".into(), "true".into())],
            cpus: 1.0,
            memory_mb: 512,
            timeout: Duration::from_secs(60),
        };
        let out = |b: &[u8]| log.write(b);
        Ok(match tree.code.ci_on_runner(job, log, &out, self.secrets.as_ref()).await {
            Dispatched::Here => {
                self.here.fetch_add(1, Ordering::SeqCst);
                log.mask(&[]);
                log.write(b"ran on roll's own runner\n");
                Check { status: CheckStatus::Success, summary: Some("passed here".into()), ..check.clone() }.into()
            }
            Dispatched::Couldnt { cause, about, why, runner } => {
                let mut r = Ran::couldnt_run(Check { status: CheckStatus::Failure, summary: Some(why), ..check.clone() }, cause, about);
                r.runner = runner;
                r
            }
            Dispatched::Ran(rr) => {
                let (status, end) = match rr.end {
                    RunnerEnd::Exited(0) => (CheckStatus::Success, JobEnd::Exited(0)),
                    RunnerEnd::Exited(c) => (CheckStatus::Failure, JobEnd::Exited(c)),
                    other => panic!("{other:?}"),
                };
                let mut r: Ran = Check { status, summary: Some(format!("on runner {}", rr.runner.name)), ..check.clone() }.into();
                r.end = Some(end);
                r.runner = Some(rr.runner);
                r
            }
        })
    }
}

/// roll secrets with one environment, `staging`, and how often it was read.
#[derive(Default)]
struct Secrets {
    reads: AtomicUsize,
}

#[async_trait]
impl code_control::SecretEnv for Secrets {
    async fn for_repo(&self, _: &str, environment: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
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

struct World {
    app: App,
    url: String,
    repo: RepoRow,
}

async fn world(toml: &str) -> World {
    let app = common::app_with(|c| {
        c.ci_runners.lease = Duration::from_millis(1500);
        c.ci_runners.claim_wait = Duration::from_millis(500);
        c.ci_runners.wait = Duration::from_secs(20);
    });
    app.repo("acme", "web").await;
    let repo = app.code.find_repo("acme", "web").unwrap();
    land(&app.code, &repo, json!({ "roll.toml": { "content": toml }, "src/lib": { "content": "one" } })).await;
    let url = app.serve().await;
    World { app, url, repo }
}

async fn land(code: &Code, repo: &RepoRow, files: Value) {
    code.land_api(repo, &Caller::Admin, &serde_json::from_value(json!({ "message": "m", "files": files })).unwrap(), None, false).await.unwrap();
}

/// A runner registered for acme, and its token.
async fn register(w: &World, name: &str) -> String {
    let (s, v) = w.app.req("POST", "/v1/code/owners/acme/ci/runners", Some(json!({ "name": name })), None).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    v["token"].as_str().unwrap().to_string()
}

async fn enable(w: &World, name: &str, environments: Value) {
    let (s, v) = w.app.req("PUT", &format!("/v1/code/repos/acme/web/ci/runners/{name}"), Some(json!({ "environments": environments })), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The runner's link: hello, then the welcome.
async fn link(w: &World, token: &str) -> Ws {
    let mut req = format!("{}/v1/code/ci/connect", w.url.replace("http://", "ws://")).into_client_request().unwrap();
    req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello = json!({ "type": "hello", "protocol": 1, "version": "test", "os": "linux", "arch": "x86_64", "slots": 2, "cpus": 4.0, "memory_mb": 8192 });
    ws.send(Message::text(hello.to_string())).await.unwrap();
    match ws.next().await {
        Some(Ok(Message::Text(t))) => assert!(t.contains("\"welcome\""), "{t}"),
        other => panic!("no welcome: {other:?}"),
    }
    ws
}

/// The next offer on the link within `secs` (pings answered), if any.
async fn offer(ws: &mut Ws, secs: u64) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let m = tokio::time::timeout_at(deadline, ws.next()).await.ok()??.ok()?;
        if let Message::Text(t) = m {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            match v["type"].as_str() {
                Some("offer") => return Some(v),
                Some("ping") => ws.send(Message::text(json!({ "type": "pong" }).to_string())).await.ok()?,
                _ => {}
            }
        }
    }
}

fn job_url(job: &str, attempt: u64, what: &str) -> String {
    format!("/v1/code/ci/jobs/{job}/{attempt}/{what}")
}

async fn call(w: &World, token: &str, path: &str, body: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::builder().method("POST").uri(path).header("authorization", format!("Bearer {token}")).body(Body::from(body)).unwrap();
    let resp = w.app.send(req).await;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn ended(w: &World, token: &str, job: &str, attempt: u64, code: i32) -> (StatusCode, Value) {
    let body = json!({ "end": { "kind": "exited", "code": code }, "prepare_ms": 5, "run_ms": 20 });
    call(w, token, &job_url(job, attempt, "ended"), body.to_string().into_bytes()).await
}

/// A change's head checked as the service checks it, in the background: its checks as they ended.
fn check_change(w: &World, via: &Arc<Via>, files: Value, trusted: bool) -> tokio::task::JoinHandle<Vec<Check>> {
    let (code, repo, via) = (w.app.code.clone(), w.repo.clone(), via.clone());
    tokio::spawn(async move {
        let c = code.create_change_as(&repo, &Caller::Admin, &json!({ "title": "c", "message": "c", "files": files }), None, trusted).await.unwrap();
        let cs = code.store.resolve_or_404(&repo.id, &c.head).unwrap();
        let settings = code.settings(&repo).await;
        let job = Job { repo: &repo, settings: &settings, stage: Stage::Change, cs, trusted, change: Some(&c), base: None, only: None, probe: false, changes: std::slice::from_ref(&c.number), rerun: None };
        code.ci_check(&job, &*via, &|| true, &|_| {}).await.unwrap()
    })
}

fn the(checks: &[Check]) -> &Check {
    checks.iter().find(|k| k.name == "test").unwrap()
}

/// Runs a job the runner was offered to its end: claim, the tree with the grant, output, end.
async fn run_offered(w: &World, token: &str, offer: &Value, output: &str, code: i32) -> Value {
    let (job, attempt) = (offer["job"].as_str().unwrap(), offer["attempt"].as_u64().unwrap());
    let (s, start) = call(w, token, &job_url(job, attempt, "claim"), b"{}".to_vec()).await;
    assert_eq!(s, StatusCode::OK, "{start}");
    let grant = start["grant"].as_str().unwrap();
    // The tree opens only with the attempt's grant, never the runner's own token.
    assert_eq!(w.app.raw("GET", &job_url(job, attempt, "tree"), None, Some(token)).await.0, StatusCode::UNAUTHORIZED);
    let (s, bundle) = w.app.raw("GET", &job_url(job, attempt, "tree"), None, Some(grant)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(&bundle[..2], &[0x1f, 0x8b], "a gzipped bundle");
    let (s, v) = call(w, token, &format!("{}?seq=1", job_url(job, attempt, "output")), output.as_bytes().to_vec()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = call(w, token, &job_url(job, attempt, "renew"), b"{}".to_vec()).await;
    assert_eq!((s, v["cancel"].as_bool()), (StatusCode::OK, Some(false)), "{v}");
    let (s, v) = ended(w, token, job, attempt, code).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    start
}

async fn run_record(w: &World, k: &Check) -> Value {
    let n = k.decision.as_ref().and_then(|d| d.run).unwrap();
    w.app.ok("GET", &format!("/v1/code/repos/acme/web/ci/runs/{n}"), None).await
}

async fn log_text(w: &World, k: &Check) -> String {
    let n = k.decision.as_ref().and_then(|d| d.run).unwrap();
    let v = w.app.ok("GET", &format!("/v1/code/repos/acme/web/ci/runs/{n}/log"), None).await;
    v["text"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn a_job_runs_on_an_enabled_runner_named_on_its_record_and_costs_nothing() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.expect("an offer");
    assert_eq!((o["repo"].as_str(), o["check"].as_str(), o["attempt"].as_u64()), (Some("acme/web"), Some("test"), Some(1)), "{o}");
    let start = run_offered(&w, &token, &o, "make: all 12 tests passed\n", 0).await;
    assert!(start["env"].as_array().unwrap().iter().all(|kv| kv[0] != "DEPLOY_TOKEN"), "{start}");
    let checks = checks.await.unwrap();
    let k = the(&checks);
    assert_eq!(k.status, CheckStatus::Success, "{k:?}");
    assert_eq!(via.here.load(Ordering::SeqCst), 0, "nothing ran on roll's own runner");
    let rec = run_record(&w, k).await;
    assert_eq!((rec["runner"]["class"].as_str(), rec["runner"]["name"].as_str()), (Some("self"), Some("box")), "{rec}");
    assert_eq!(rec["cost"]["price_nanos"], 0, "{rec}");
    assert!(rec["cost"]["free"].as_str().unwrap().contains("owner's own runner"), "{rec}");
    assert!(log_text(&w, k).await.contains("all 12 tests passed"));
    // The same end again is answered, never counted twice.
    let (job, attempt) = (o["job"].as_str().unwrap(), o["attempt"].as_u64().unwrap());
    let (s, v) = ended(&w, &token, job, attempt, 1).await;
    assert_eq!((s, v["already"].as_bool()), (StatusCode::OK, Some(true)), "{v}");
    assert_eq!(run_record(&w, k).await["status"], "success");
    let usage = w.app.ok("GET", "/v1/code/owners/acme/ci/usage", None).await;
    assert_eq!(usage["totals"]["price_nanos"], 0, "{usage}");
}

#[tokio::test]
async fn a_runner_not_enabled_for_a_repo_and_an_untrusted_head_get_nothing() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    let other = register(&w, "other").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let mut ws_other = link(&w, &other).await;
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.expect("an offer to the enabled runner");
    assert!(offer(&mut ws_other, 2).await.is_none(), "a runner the repo didn't enable is offered nothing");
    // Its claim of the job finds no such job.
    let (job, attempt) = (o["job"].as_str().unwrap(), o["attempt"].as_u64().unwrap());
    assert_eq!(call(&w, &other, &job_url(job, attempt, "claim"), b"{}".to_vec()).await.0, StatusCode::NOT_FOUND);
    run_offered(&w, &token, &o, "ok\n", 0).await;
    assert_eq!(the(&checks.await.unwrap()).status, CheckStatus::Success);
    // Code from outside the repo never goes to a runner: roll's own runner runs it.
    assert_eq!(w.app.code.ci_runner_route(&w.repo.id, None, false).unwrap(), Route::Roll);
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "three" } }), false).await.unwrap();
    assert_eq!(the(&checks).status, CheckStatus::Success);
    assert_eq!(via.here.load(Ordering::SeqCst), 1);
    assert!(offer(&mut ws, 2).await.is_none(), "no offer of an untrusted head");
}

#[tokio::test]
async fn a_lost_lease_is_rolls_failure_retried_and_the_late_end_is_refused() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let (job, attempt) = (o["job"].as_str().unwrap().to_string(), o["attempt"].as_u64().unwrap());
    let (s, _) = call(&w, &token, &job_url(&job, attempt, "claim"), b"{}".to_vec()).await;
    assert_eq!(s, StatusCode::OK);
    // It never renews: the lease (1.5 s here) lapses, and the run is roll's failure.
    let checks = checks.await.unwrap();
    let k = the(&checks);
    assert!(k.decision.as_ref().unwrap().errored, "{k:?}");
    assert_eq!(run_record(&w, k).await["outcome"]["whose"], "roll");
    // Its end, late: refused, and the record keeps roll's failure.
    assert_eq!(ended(&w, &token, &job, attempt, 0).await.0, StatusCode::CONFLICT);
    assert_eq!(call(&w, &token, &job_url(&job, attempt, "renew"), b"{}".to_vec()).await.0, StatusCode::CONFLICT);
    assert!(run_record(&w, k).await["decision"]["kind"] == "run");
    assert!(run_record(&w, k).await["outcome"]["kind"] == "couldnt_run");
    // Tried again, it's a new job, and its end is the one that counts.
    let again = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o2 = offer(&mut ws, 10).await.unwrap();
    assert_ne!(o2["job"], o["job"]);
    run_offered(&w, &token, &o2, "ok\n", 0).await;
    assert_eq!(the(&again.await.unwrap()).status, CheckStatus::Success);
}

#[tokio::test]
async fn output_before_the_log_is_armed_is_refused() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let (job, attempt) = (o["job"].as_str().unwrap(), o["attempt"].as_u64().unwrap());
    // Before its claim (so before the values are read and the log armed): nothing is taken.
    let (s, _) = call(&w, &token, &format!("{}?seq=1", job_url(job, attempt, "output")), b"EARLY unmasked bytes\n".to_vec()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    run_offered(&w, &token, &o, "after the start\n", 0).await;
    let k = the(&checks.await.unwrap()).clone();
    let text = log_text(&w, &k).await;
    assert!(text.contains("after the start") && !text.contains("EARLY"), "{text}");
}

#[tokio::test]
async fn secrets_go_only_to_a_runner_allowed_their_environment_and_are_masked() {
    let w = world("[checks.test]\nimage = \"busybox\"\nrun = \"deploy\"\nsecrets = \"staging\"\npaths = [\"src/**\"]\n").await;
    let secrets = Arc::new(Secrets::default());
    let via = Arc::new(Via { here: AtomicUsize::new(0), secrets: Some(secrets.clone()) });
    let token = register(&w, "box").await;
    // Enabled with no environments (the default): staging's values never go to it.
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true).await.unwrap();
    let k = the(&checks);
    assert_eq!(k.status, CheckStatus::Failure);
    assert!(k.summary.as_deref().unwrap().contains("may receive the secrets environment staging"), "{k:?}");
    assert_eq!(secrets.reads.load(Ordering::SeqCst), 0, "nothing was read");
    assert!(offer(&mut ws, 2).await.is_none(), "nothing was offered");
    // Allowed staging: its values go in that attempt's start, and the log masks them.
    enable(&w, "box", json!(["staging"])).await;
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "three" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let start = run_offered(&w, &token, &o, "token is s3cret-staging-value\n", 0).await;
    assert!(start["env"].as_array().unwrap().iter().any(|kv| kv[0] == "DEPLOY_TOKEN" && kv[1] == "s3cret-staging-value"), "{start:?}");
    let k = the(&checks.await.unwrap()).clone();
    let text = log_text(&w, &k).await;
    assert!(text.contains("token is ***") && !text.contains("s3cret"), "{text}");
}

#[tokio::test]
async fn a_runners_passes_stand_only_for_its_own_runs_and_go_when_it_is_disabled() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let files = json!({ "src/lib": { "content": "two" } });
    let checks = check_change(&w, &via, files.clone(), true);
    let o = offer(&mut ws, 10).await.unwrap();
    run_offered(&w, &token, &o, "ok\n", 0).await;
    assert_eq!(the(&checks.await.unwrap()).status, CheckStatus::Success);
    // The same tree again, going to the same runner: its pass stands, and says whose it was.
    let checks = check_change(&w, &via, files.clone(), true).await.unwrap();
    let d = the(&checks).decision.clone().unwrap();
    assert_eq!(d.kind, DecisionKind::TestedTree, "{d:?}");
    assert!(d.from_runner.as_deref().is_some_and(|r| r.starts_with("run_")), "{d:?}");
    // With a second runner enabled the run could go to either: neither's pass stands for it.
    let other = register(&w, "other").await;
    enable(&w, "other", json!([])).await;
    let mut ws_other = link(&w, &other).await;
    let checks = check_change(&w, &via, files.clone(), true);
    let o = tokio::select! {
        o = offer(&mut ws, 10) => o.unwrap(),
        o = offer(&mut ws_other, 10) => o.unwrap(),
    };
    run_offered(&w, &token, &o, "ok\n", 0).await;
    assert_eq!(the(&checks.await.unwrap()).decision.as_ref().unwrap().kind, DecisionKind::Run);
    // Disabled (both): their passes are void, and roll's own runner runs it.
    for name in ["box", "other"] {
        let (s, _) = w.app.req("DELETE", &format!("/v1/code/repos/acme/web/ci/runners/{name}"), None, None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let checks = check_change(&w, &via, files, true).await.unwrap();
    assert_eq!(the(&checks).decision.as_ref().unwrap().kind, DecisionKind::Run);
    assert_eq!(via.here.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn revoking_a_runner_closes_its_link_and_its_token_stops_working() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    let mut ws = link(&w, &token).await;
    let runners = w.app.ok("GET", "/v1/code/owners/acme/ci/runners", None).await;
    let id = runners["runners"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(runners["runners"][0]["online"], true, "{runners}");
    assert!(runners.to_string().find("rlci_").is_none(), "a token is never listed");
    let (s, _) = w.app.req("DELETE", &format!("/v1/code/owners/acme/ci/runners/{id}"), None, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(c))) => return c.map(|c| u16::from(c.code)),
                Some(Ok(_)) => continue,
                _ => return None,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(closed, Some(4401));
    assert_eq!(w.app.raw("GET", "/v1/code/ci/connect", None, Some(&token)).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn with_the_fallback_on_a_check_whose_runners_are_away_runs_on_rolls_own() {
    let w = world(TOML).await;
    register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let (s, v) = w.app.req("PATCH", "/v1/code/repos/acme/web/ci/runners", Some(json!({ "fallback": true })), None).await;
    assert_eq!((s, v["fallback"].as_bool()), (StatusCode::OK, Some(true)), "{v}");
    let via = Arc::new(Via::default());
    // `box` has no link up: the check runs here at once.
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true).await.unwrap();
    assert_eq!(the(&checks).status, CheckStatus::Success);
    assert_eq!(via.here.load(Ordering::SeqCst), 1);
}
