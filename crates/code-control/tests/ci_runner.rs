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
                    RunnerEnd::TimedOut => (CheckStatus::Failure, JobEnd::TimedOut),
                    RunnerEnd::OutOfMemory => (CheckStatus::Failure, JobEnd::OutOfMemory),
                    // A person stopped it: roll CI records the run as cancelled.
                    RunnerEnd::Stopped => {
                        let mut r: Ran = Check { status: CheckStatus::Cancelled, summary: Some("stopped".into()), ..check.clone() }.into();
                        r.runner = Some(rr.runner);
                        return Ok(r);
                    }
                    RunnerEnd::Couldnt { cause, about, why } => {
                        let mut r = Ran::couldnt_run(Check { status: CheckStatus::Failure, summary: Some(why), ..check.clone() }, cause, about);
                        r.runner = Some(rr.runner);
                        return Ok(r);
                    }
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
    world_with(toml, |_| {}).await
}

async fn world_with(toml: &str, f: impl FnOnce(&mut code_control::ci_runners::RunnerConfig)) -> World {
    let app = common::app_with(|c| {
        c.ci_runners.lease = Duration::from_millis(1500);
        // Long enough that a slow claim (Postgres, a loaded machine) is never overtaken by the fallback.
        c.ci_runners.claim_wait = Duration::from_secs(10);
        c.ci_runners.wait = Duration::from_secs(20);
        f(&mut c.ci_runners);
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
    let (mut ws, _) = tokio_tungstenite::connect_async(connect_request(w, token)).await.unwrap();
    let hello = json!({ "type": "hello", "protocol": 1, "version": "test", "os": "linux", "arch": "x86_64", "slots": 2, "cpus": 4.0, "memory_mb": 8192 });
    ws.send(Message::text(hello.to_string())).await.unwrap();
    match ws.next().await {
        Some(Ok(Message::Text(t))) => assert!(t.contains("\"welcome\""), "{t}"),
        other => panic!("no welcome: {other:?}"),
    }
    ws
}

/// A claim's body: a fresh process key's public half (what the attempt's values are sealed to).
fn claim_body() -> Vec<u8> {
    claim_with(&agent_proto::seal::key_pair().1)
}

fn claim_with(public: &str) -> Vec<u8> {
    json!({ "seal_key": public }).to_string().into_bytes()
}

fn connect_request(w: &World, token: &str) -> tokio_tungstenite::tungstenite::http::Request<()> {
    let mut req = format!("{}/v1/code/ci/connect", w.url.replace("http://", "ws://")).into_client_request().unwrap();
    req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    req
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
    check_change_in(w, &w.repo, via, files, trusted)
}

fn check_change_in(w: &World, repo: &RepoRow, via: &Arc<Via>, files: Value, trusted: bool) -> tokio::task::JoinHandle<Vec<Check>> {
    let (code, repo, via) = (w.app.code.clone(), repo.clone(), via.clone());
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
    run_offered_with(w, token, offer, output, code, &agent_proto::seal::key_pair().1).await
}

/// [`run_offered`], claiming with the process key whose public half is `public`.
async fn run_offered_with(w: &World, token: &str, offer: &Value, output: &str, code: i32, public: &str) -> Value {
    let (job, attempt) = (offer["job"].as_str().unwrap(), offer["attempt"].as_u64().unwrap());
    let (s, start) = call(w, token, &job_url(job, attempt, "claim"), claim_with(public)).await;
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
    // What the repo's managers may enable: the owner's runners by name and state, nothing more.
    let options = w.app.ok("GET", "/v1/code/repos/acme/web/ci/runner-options", None).await;
    let seen: Vec<(&str, bool)> = options["runners"].as_array().unwrap().iter().map(|r| (r["name"].as_str().unwrap(), r["enabled"].as_bool().unwrap())).collect();
    assert_eq!(seen, [("box", true), ("other", false)], "{options}");
    assert!(options["runners"][0].get("machine").is_none() && options["runners"][0].get("repos").is_none(), "{options}");
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.expect("an offer to the enabled runner");
    assert!(offer(&mut ws_other, 2).await.is_none(), "a runner the repo didn't enable is offered nothing");
    // Its claim of the job finds no such job.
    let (job, attempt) = (o["job"].as_str().unwrap(), o["attempt"].as_u64().unwrap());
    assert_eq!(call(&w, &other, &job_url(job, attempt, "claim"), claim_body()).await.0, StatusCode::NOT_FOUND);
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
    let (s, _) = call(&w, &token, &job_url(&job, attempt, "claim"), claim_body()).await;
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
    // Allowed staging: its values go in that attempt's start, sealed to the key the claiming
    // process sent with its claim (never in the clear), and the log masks them.
    enable(&w, "box", json!(["staging"])).await;
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "three" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let (key, public) = agent_proto::seal::key_pair();
    let start = run_offered_with(&w, &token, &o, "token is s3cret-staging-value\n", 0, &public).await;
    assert!(!start.to_string().contains("s3cret"), "a value in the clear: {start}");
    let sealed: agent_proto::SealedSecret = serde_json::from_value(start["sealed_env"].clone()).unwrap();
    let context = agent_proto::ci::Start::seal_context(o["job"].as_str().unwrap(), o["attempt"].as_u64().unwrap() as u32);
    let opened: Vec<(String, String)> = serde_json::from_slice(&agent_proto::seal::open_with(&key, &context, &sealed).unwrap()).unwrap();
    assert_eq!(opened, vec![("DEPLOY_TOKEN".to_string(), "s3cret-staging-value".to_string())]);
    assert!(agent_proto::seal::open_with(&agent_proto::seal::key_pair().0, &context, &sealed).is_err(), "another key opens nothing");
    let k = the(&checks.await.unwrap()).clone();
    let text = log_text(&w, &k).await;
    assert!(text.contains("token is ***") && !text.contains("s3cret"), "{text}");
    // What a runner says about why a job couldn't run is masked where the run is, and never
    // kept in the job's row.
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "four" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let (job, attempt) = (o["job"].as_str().unwrap().to_string(), o["attempt"].as_u64().unwrap());
    assert_eq!(call(&w, &token, &job_url(&job, attempt, "claim"), claim_body()).await.0, StatusCode::OK);
    let body = json!({ "end": { "kind": "couldnt", "whose": "runner", "why": "disk full near s3cret-staging-value" }, "prepare_ms": 1, "run_ms": 0 });
    assert_eq!(call(&w, &token, &job_url(&job, attempt, "ended"), body.to_string().into_bytes()).await.0, StatusCode::OK);
    let k = the(&checks.await.unwrap()).clone();
    let summary = k.summary.clone().unwrap_or_default();
    assert!(summary.contains("disk full near ***") && !summary.contains("s3cret"), "{summary}");
    let kept: String = w.app.code.db.sql().query_row("SELECT ended_json FROM ci_runner_jobs WHERE id = ?", [&job], |r| r.get(0)).unwrap();
    assert!(!kept.contains("s3cret") && !kept.contains("disk full"), "{kept}");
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
    // Both are offered it, and both offers are read: one left unread on box's link would be the
    // next thing this test reads there, for a job that has ended by then.
    let (o, also) = tokio::join!(offer(&mut ws, 10), offer(&mut ws_other, 10));
    let o = o.unwrap();
    assert_eq!(also.unwrap()["job"], o["job"]);
    run_offered(&w, &token, &o, "ok\n", 0).await;
    assert_eq!(the(&checks.await.unwrap()).decision.as_ref().unwrap().kind, DecisionKind::Run);
    // With the fallback on, a run may end up on roll's own runner: only roll's passes stand for
    // it, even with one runner enabled.
    let (s, _) = w.app.req("DELETE", "/v1/code/repos/acme/web/ci/runners/other", None, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    w.app.req("PATCH", "/v1/code/repos/acme/web/ci/runners", Some(json!({ "fallback": true })), None).await;
    let checks = check_change(&w, &via, files.clone(), true);
    let o = offer(&mut ws, 10).await.unwrap();
    run_offered(&w, &token, &o, "ok\n", 0).await;
    assert_eq!(the(&checks.await.unwrap()).decision.as_ref().unwrap().kind, DecisionKind::Run, "box's pass doesn't stand with the fallback on");
    w.app.req("PATCH", "/v1/code/repos/acme/web/ci/runners", Some(json!({ "fallback": false })), None).await;
    enable(&w, "other", json!([])).await;
    // A job waiting for them when they're disabled ends at once (it never waits out its hour).
    let waiting = check_change(&w, &via, json!({ "src/lib": { "content": "waits" } }), true);
    assert!(offer(&mut ws, 10).await.is_some());
    for name in ["box", "other"] {
        let (s, _) = w.app.req("DELETE", &format!("/v1/code/repos/acme/web/ci/runners/{name}"), None, None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let k = the(&tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("the waiting check ends").unwrap()).clone();
    assert!(k.decision.as_ref().unwrap().errored, "{k:?}");
    enable(&w, "box", json!([])).await;
    enable(&w, "other", json!([])).await;
    // Disabled (both): their passes are void, and roll's own runner runs it.
    for name in ["box", "other"] {
        let (s, _) = w.app.req("DELETE", &format!("/v1/code/repos/acme/web/ci/runners/{name}"), None, None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let checks = check_change(&w, &via, files, true).await.unwrap();
    assert_eq!(the(&checks).decision.as_ref().unwrap().kind, DecisionKind::Run);
    assert_eq!(via.here.load(Ordering::SeqCst), 1);
}

/// Revoking closes the link and stops the token; the owner's list still shows the runner a while,
/// revoked (when, by whom, when it was last seen), and its name is free to register again.
#[tokio::test]
async fn revoking_a_runner_closes_its_link_and_its_token_stops_working() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    let mut ws = link(&w, &token).await;
    let runners = w.app.ok("GET", "/v1/code/owners/acme/ci/runners", None).await;
    let id = runners["runners"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(runners["runners"][0]["online"], true, "{runners}");
    assert!(runners["runners"][0]["last_seen_at"].is_i64() && runners["runners"][0]["revoked"] == false, "{runners}");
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
    let listed = w.app.ok("GET", "/v1/code/owners/acme/ci/runners", None).await;
    let r = &listed["runners"][0];
    assert_eq!((r["id"].as_str(), r["revoked"].as_bool(), r["revoked_by"].as_str(), r["online"].as_bool()), (Some(id.as_str()), Some(true), Some("admin"), Some(false)), "{listed}");
    assert!(r["revoked_at"].is_i64() && r["last_seen_at"].is_i64(), "{listed}");
    register(&w, "box").await;
    let listed = w.app.ok("GET", "/v1/code/owners/acme/ci/runners", None).await;
    let states: Vec<(bool, &str)> = listed["runners"].as_array().unwrap().iter().map(|r| (r["revoked"].as_bool().unwrap(), r["name"].as_str().unwrap())).collect();
    assert_eq!(states, [(false, "box"), (true, "box")], "the live one first, then the revoked one: {listed}");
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

#[tokio::test]
async fn a_repo_moved_to_another_owner_keeps_nothing_of_the_old_owners_runner() {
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
    // A check waiting for box when the repo moves stops waiting (its job given up).
    let waiting = check_change(&w, &via, json!({ "src/lib": { "content": "three" } }), true);
    assert!(offer(&mut ws, 10).await.is_some());
    let (s, v) = w.app.req("POST", "/v1/code/owners", Some(json!({ "name": "beta", "kind": "org" })), None).await;
    assert!(s.is_success(), "{v}");
    let (s, v) = w.app.req("POST", "/v1/code/repos/acme/web/transfer", Some(json!({ "owner": "beta" })), None).await;
    assert!(s.is_success(), "{v}");
    let k = the(&tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("the waiting check ends").unwrap()).clone();
    assert!(k.decision.as_ref().unwrap().errored, "{k:?}");
    // Under beta: no runner shows, none is routed to, and box's pass stands for nothing.
    let v = w.app.ok("GET", "/v1/code/repos/beta/web/ci/runners", None).await;
    assert_eq!(v["runners"], json!([]), "{v}");
    let repo = w.app.code.find_repo("beta", "web").unwrap();
    assert_eq!(w.app.code.ci_runner_route(&repo.id, None, true).unwrap(), Route::Roll);
    let (code, via2) = (w.app.code.clone(), via.clone());
    let checks = tokio::spawn(async move {
        let c = code.create_change_as(&repo, &Caller::Admin, &json!({ "title": "c", "message": "c", "files": files }), None, true).await.unwrap();
        let cs = code.store.resolve_or_404(&repo.id, &c.head).unwrap();
        let settings = code.settings(&repo).await;
        let job = Job { repo: &repo, settings: &settings, stage: Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: std::slice::from_ref(&c.number), rerun: None };
        code.ci_check(&job, &*via2, &|| true, &|_| {}).await.unwrap()
    })
    .await
    .unwrap();
    assert_eq!(the(&checks).decision.as_ref().unwrap().kind, DecisionKind::Run, "box's pass doesn't stand under beta");
    assert_eq!(via.here.load(Ordering::SeqCst), 1, "it ran on roll's own runner");
    assert!(offer(&mut ws, 2).await.is_none(), "box is offered nothing of beta's");
    let left: i64 = w.app.code.db.sql().query_row("SELECT COUNT(*) FROM ci_runner_results", (), |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
    // A job queued with the route read just before the move (acme's, for box) isn't written.
    let box_id = w.app.code.db.sql().query_row("SELECT id FROM ci_runners WHERE name = 'box'", (), |r| r.get::<_, String>(0)).unwrap();
    let stale = code_control::ci_runners::store::JobRow {
        id: "cij_stale".into(),
        repo_id: w.repo.id.clone(),
        owner_id: w.repo.owner_id.clone(),
        run: 0,
        check: "test".into(),
        changeset: "cs_0".into(),
        environment: None,
        runners: vec![box_id],
        image: "busybox".into(),
        cpus: 1.0,
        memory_mb: 512,
        attempt: 0,
        runner_id: None,
        lease_until: None,
        state: "waiting".into(),
        grant_hash: None,
        deadline: i64::MAX / 2,
        end: None,
    };
    assert_eq!(code_control::ci_runners::store::insert_job(w.app.code.db.sql(), &stale).unwrap(), None);
    assert!(offer(&mut ws, 2).await.is_none());
}

#[tokio::test]
async fn a_stalled_tree_answer_holds_up_no_other_owner_and_a_tree_goes_at_most_twice() {
    let two = "[checks.a]\nimage = \"busybox\"\nrun = \"a\"\n[checks.b]\nimage = \"busybox\"\nrun = \"b\"\n";
    let w = world_with(two, |c| {
        c.tree_builds = 1;
        c.tree_answers = 3;
        c.tree_answers_per_owner = 1;
        c.tree_answer_deadline = Duration::from_secs(2);
        // Nothing renews here while the stalled answer waits out its deadline.
        c.lease = Duration::from_secs(30);
    })
    .await;
    let token = register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let _checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let (o1, o2) = (offer(&mut ws, 10).await.unwrap(), offer(&mut ws, 10).await.unwrap());
    // Another owner, its runner and its job on the same node.
    w.app.repo("beta", "api").await;
    let beta = w.app.code.find_repo("beta", "api").unwrap();
    land(&w.app.code, &beta, json!({ "roll.toml": { "content": "[checks.c]\nimage = \"busybox\"\nrun = \"c\"\n" } })).await;
    let (s, v) = w.app.req("POST", "/v1/code/owners/beta/ci/runners", Some(json!({ "name": "bee" })), None).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let bee = v["token"].as_str().unwrap().to_string();
    assert_eq!(w.app.req("PUT", "/v1/code/repos/beta/api/ci/runners/bee", Some(json!({})), None).await.0, StatusCode::OK);
    let mut ws_bee = link(&w, &bee).await;
    let _beta_checks = check_change_in(&w, &beta, &via, json!({ "x": { "content": "x" } }), true);
    let o3 = offer(&mut ws_bee, 10).await.unwrap();
    let grant = |token: &str, o: &Value| {
        let (w, token, o) = (&w, token.to_string(), o.clone());
        async move {
            let (job, attempt) = (o["job"].as_str().unwrap().to_string(), o["attempt"].as_u64().unwrap());
            let (s, start) = call(w, &token, &job_url(&job, attempt, "claim"), claim_body()).await;
            assert_eq!(s, StatusCode::OK, "{start}");
            (job_url(&job, attempt, "tree"), start["grant"].as_str().unwrap().to_string())
        }
    };
    let (t1, g1) = grant(&token, &o1).await;
    let (t2, g2) = grant(&token, &o2).await;
    let (t3, g3) = grant(&bee, &o3).await;
    let get = |path: &str, grant: &str| Request::builder().method("GET").uri(path).header("authorization", format!("Bearer {grant}")).body(Body::empty()).unwrap();
    // A wrong grant spends nothing: no place, no permit, no fetch.
    for _ in 0..10 {
        assert_eq!(w.app.send(get(&t1, "rlg_junk")).await.status(), StatusCode::UNAUTHORIZED);
    }
    // One of acme's answers is being read slowly (not at all, here): acme's next waits (503)…
    let stalled = w.app.send(get(&t1, &g1)).await;
    assert_eq!(stalled.status(), StatusCode::OK);
    assert_eq!(w.app.send(get(&t2, &g2)).await.status(), StatusCode::SERVICE_UNAVAILABLE);
    // …but another owner's isn't held up.
    let r = w.app.send(get(&t3, &g3)).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(&axum::body::to_bytes(r.into_body(), 64 << 20).await.unwrap()[..2], &[0x1f, 0x8b]);
    // Past its deadline the stalled answer ends (in an error, never as a whole tree) and its place
    // is acme's again.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(axum::body::to_bytes(stalled.into_body(), 64 << 20).await.is_err(), "a stalled answer past its deadline ends in an error");
    // The 503 spent nothing: the second tree still has both its fetches; a third is refused.
    for _ in 0..2 {
        let r = w.app.send(get(&t2, &g2)).await;
        assert_eq!(r.status(), StatusCode::OK);
        axum::body::to_bytes(r.into_body(), 64 << 20).await.unwrap();
    }
    assert_eq!(w.app.send(get(&t2, &g2)).await.status(), StatusCode::UNAUTHORIZED, "a third fetch of one attempt");
}

#[tokio::test]
async fn a_runner_that_floods_roll_is_slowed_and_cut_off() {
    let w = world_with(TOML, |c| c.calls_per_sec = 1).await;
    let token = register(&w, "box").await;
    let mut ws = link(&w, &token).await;
    // A second link at once is refused: links of one runner are spaced out.
    match tokio_tungstenite::connect_async(connect_request(&w, &token)).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS),
        other => panic!("a second link at once: {:?}", other.map(|_| ())),
    }
    // Job calls past its budget (here 1 a second, 10 at once) are answered 429…
    let mut slowed = 0;
    for _ in 0..20 {
        if call(&w, &token, &job_url("cij_none", 1, "ended"), b"{}".to_vec()).await.0 == StatusCode::TOO_MANY_REQUESTS {
            slowed += 1;
        }
    }
    assert!(slowed >= 9, "{slowed} of 20 refused");
    // …while its renewals, a budget of their own, still go through (busy jobs' output can't
    // starve another job's lease).
    assert_eq!(call(&w, &token, &job_url("cij_none", 1, "renew"), b"{}".to_vec()).await.0, StatusCode::NOT_FOUND);
    // A link sending far more frames than a runner needs is closed.
    for _ in 0..=code_control::ci_runners::link::MAX_FRAMES {
        if ws.send(Message::text(json!({ "type": "pong" }).to_string())).await.is_err() {
            break;
        }
    }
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
    assert_eq!(closed, Some(4429));
}

#[tokio::test]
async fn a_stopped_runs_output_up_to_the_stop_is_kept() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let (job, attempt) = (o["job"].as_str().unwrap().to_string(), o["attempt"].as_u64().unwrap());
    assert_eq!(call(&w, &token, &job_url(&job, attempt, "claim"), claim_body()).await.0, StatusCode::OK);
    assert_eq!(call(&w, &token, &format!("{}?seq=1", job_url(&job, attempt, "output")), b"before the stop\n".to_vec()).await.0, StatusCode::OK);
    // A person cancels the change's run while it goes.
    let runs = w.app.code.db.ci_runs(&w.repo.id, &code_control::ci::RunFilter { limit: 10, ..Default::default() }).unwrap();
    let n = runs.iter().find(|r| r.status == "running").expect("a running run").number;
    let app = w.app.router.clone();
    let cancel = tokio::spawn(async move {
        let req = Request::builder().method("POST").uri(format!("/v1/code/repos/acme/web/ci/runs/{n}/cancel")).body(Body::empty()).unwrap();
        tower::ServiceExt::oneshot(app, req).await.unwrap().status()
    });
    // The runner hears it at its next call, sends what the job printed up to then, and its end.
    let mut told = false;
    for _ in 0..50 {
        let (s, v) = call(&w, &token, &job_url(&job, attempt, "renew"), b"{}".to_vec()).await;
        if s == StatusCode::OK && v["cancel"] == true {
            told = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(told, "the runner was told to stop");
    let (s, v) = call(&w, &token, &format!("{}?seq=2", job_url(&job, attempt, "output")), b"killed after this\n".to_vec()).await;
    assert_eq!((s, v["cancel"].as_bool()), (StatusCode::OK, Some(true)), "{v}");
    let body = json!({ "end": { "kind": "couldnt", "whose": "runner", "why": "roll stopped it" }, "prepare_ms": 1, "run_ms": 5 });
    assert_eq!(call(&w, &token, &job_url(&job, attempt, "ended"), body.to_string().into_bytes()).await.0, StatusCode::OK);
    assert!(cancel.await.unwrap().is_success());
    let k = the(&checks.await.unwrap()).clone();
    assert_eq!(k.status, CheckStatus::Cancelled, "{k:?}");
    let text = log_text(&w, &k).await;
    assert!(text.contains("before the stop") && text.contains("killed after this"), "{text}");
    assert_eq!(run_record(&w, &k).await["log"]["incomplete"], false);
}

#[tokio::test]
async fn one_token_on_two_processes_each_gets_its_own_sealed_values_and_the_newer_link_wins() {
    let toml = "[checks.a]\nimage = \"busybox\"\nrun = \"a\"\nsecrets = \"staging\"\n[checks.b]\nimage = \"busybox\"\nrun = \"b\"\nsecrets = \"staging\"\n";
    let w = world(toml).await;
    let via = Arc::new(Via { here: AtomicUsize::new(0), secrets: Some(Arc::new(Secrets::default())) });
    let token = register(&w, "box").await;
    enable(&w, "box", json!(["staging"])).await;
    let mut ws_a = link(&w, &token).await;
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let (o1, o2) = (offer(&mut ws_a, 10).await.unwrap(), offer(&mut ws_a, 10).await.unwrap());
    // Two processes with the same token claim one job each, each with its own key.
    let (key_a, public_a) = agent_proto::seal::key_pair();
    let (key_b, public_b) = agent_proto::seal::key_pair();
    let start_a = run_offered_with(&w, &token, &o1, "a\n", 0, &public_a).await;
    let start_b = run_offered_with(&w, &token, &o2, "b\n", 0, &public_b).await;
    let opens = |start: &Value, o: &Value, key: &[u8; 32]| {
        let sealed: agent_proto::SealedSecret = serde_json::from_value(start["sealed_env"].clone()).unwrap();
        let context = agent_proto::ci::Start::seal_context(o["job"].as_str().unwrap(), o["attempt"].as_u64().unwrap() as u32);
        agent_proto::seal::open_with(key, &context, &sealed).is_ok()
    };
    assert!(opens(&start_a, &o1, &key_a) && opens(&start_b, &o2, &key_b), "each opens its own");
    assert!(!opens(&start_a, &o1, &key_b) && !opens(&start_b, &o2, &key_a), "neither opens the other's");
    let checks = checks.await.unwrap();
    assert!(checks.iter().all(|k| k.status == CheckStatus::Success), "{checks:?}");
    // The newer process's link replaces the older one's (which stops), wherever each is held.
    tokio::time::sleep(code_control::ci_runners::RECONNECT_EVERY).await;
    let _ws_b = link(&w, &token).await;
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws_a.next().await {
                Some(Ok(Message::Close(c))) => return c.map(|c| u16::from(c.code)),
                Some(Ok(_)) => continue,
                _ => return None,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(closed, Some(4409));
}

/// `roll ci runner login`: the machine asks for a code, a person who manages the owner confirms
/// it (the agents' approve and lookup don't take a runner's code, and a wrong code is a guess,
/// counted), and the machine's poll takes the runner's token once, registered by that person.
#[tokio::test]
async fn a_runner_signs_in_with_a_code_its_owners_manager_confirms() {
    let w = world(TOML).await;
    let (s, login) = w.app.req("POST", "/v1/code/ci/runners/login", Some(json!({ "name": "build-box", "hostname": "bb1", "os": "linux" })), None).await;
    assert_eq!(s, StatusCode::OK, "{login}");
    let (code, device) = (login["user_code"].as_str().unwrap().to_string(), login["device_code"].as_str().unwrap().to_string());
    assert!(login["verification_uri"].as_str().unwrap().ends_with(&format!("/app/agents/connect?code={code}&for=ci-runner")), "{login}");
    let poll = || w.app.req("POST", "/v1/code/ci/runners/login/poll", Some(json!({ "device_code": device })), None);
    assert_eq!(poll().await.1["status"], "pending");
    // Not an agent machine's login: the agents' routes don't find it, nor its poll.
    assert_eq!(w.app.req("GET", &format!("/v1/code/agents/acme/login/{code}"), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.app.req("POST", "/v1/code/agents/acme/login/approve", Some(json!({ "user_code": code })), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.app.req("POST", "/v1/code/agents/login/poll", Some(json!({ "device_code": device })), None).await.1["status"], "expired");
    // What the person confirming sees: the machine it is.
    let p = w.app.ok("GET", &format!("/v1/code/owners/acme/ci/runners/login/{}", code.to_lowercase().replace('-', "")), None).await;
    assert_eq!((p["name"].as_str(), p["hostname"].as_str(), p["os"].as_str()), (Some("build-box"), Some("bb1"), Some("linux")), "{p}");
    let (s, _) = w.app.req("POST", "/v1/code/owners/acme/ci/runners/login/approve", Some(json!({ "user_code": code })), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, got) = poll().await;
    assert_eq!((got["status"].as_str(), got["owner"].as_str(), got["name"].as_str()), (Some("approved"), Some("acme"), Some("build-box")), "{got}");
    let token = got["token"].as_str().unwrap().to_string();
    assert!(roll_auth::credentials::checksum_ok(&token), "a checksummed rlci_ token");
    // Once: the login is gone.
    assert_eq!(poll().await.1["status"], "expired");
    let (s, me) = w.app.raw("GET", "/v1/code/ci/connect", None, Some(&token)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(String::from_utf8_lossy(&me).contains("build-box"));
    let runners = w.app.ok("GET", "/v1/code/owners/acme/ci/runners", None).await;
    assert_eq!(runners["runners"][0]["registered_by"], "admin", "{runners}");
    // Codes are short: wrong ones are counted per person (the agents' two misses above too, one
    // count for both kinds), and past ten they're refused a while.
    let mut said = Vec::new();
    for _ in 0..10 {
        said.push(w.app.req("POST", "/v1/code/owners/acme/ci/runners/login/approve", Some(json!({ "user_code": "BCDF-GHJK" })), None).await.0);
    }
    assert_eq!((said[0], said[7], said[8], said[9]), (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND, StatusCode::TOO_MANY_REQUESTS, StatusCode::TOO_MANY_REQUESTS));
}

/// A runner token found leaked (roll code's landings, GitHub's secret scanning: roll-access hands
/// an `rlci_` token to `Code::revoke_leaked_runner`) is revoked on sight, as a manager's revoke:
/// its link closes, the job it held is roll's failure, and each repo it served audits where it
/// was found. Its tokens are checksummed roll secrets, so scanners know one when they see it.
#[tokio::test]
async fn a_leaked_runner_token_is_revoked_on_sight() {
    let w = world(TOML).await;
    let token = register(&w, "box").await;
    assert_eq!(roll_auth::credentials::kind_in(&format!("CI_TOKEN={token}")), Some("a roll token"), "{token}");
    enable(&w, "box", json!([])).await;
    let mut ws = link(&w, &token).await;
    let via = Arc::new(Via::default());
    let checks = check_change(&w, &via, json!({ "src/lib": { "content": "two" } }), true);
    let o = offer(&mut ws, 10).await.unwrap();
    let (job, attempt) = (o["job"].as_str().unwrap().to_string(), o["attempt"].as_u64().unwrap());
    assert_eq!(call(&w, &token, &job_url(&job, attempt, "claim"), claim_body()).await.0, StatusCode::OK);
    let what = w.app.code.revoke_leaked_runner(&token, "found in acme/site .env at 1a2b3c").expect("a live runner's token");
    assert!(what.contains("acme") && what.contains("box"), "{what}");
    assert_eq!(w.app.code.revoke_leaked_runner(&token, "found again"), None, "revoked once");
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
    let k = the(&checks.await.unwrap()).clone();
    assert!(k.decision.as_ref().unwrap().errored, "roll's failure, retried: {k:?}");
    let audit = w.app.ok("GET", "/v1/code/repos/acme/web/audit", None).await.to_string();
    assert!(audit.contains("ci_runner_revoked") && audit.contains("found in acme/site .env at 1a2b3c"), "{audit}");
}

/// roll secrets whose reads for one runner (`slow`) wait until the test lets them go, then fail
/// (`fail`) or answer; any other runner's are answered at once.
struct SlowSecrets {
    slow: parking_lot::Mutex<String>,
    gate: tokio::sync::Semaphore,
    fail: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl code_control::SecretEnv for SlowSecrets {
    async fn for_repo(&self, _: &str, _: &str, consumer: &str) -> anyhow::Result<Vec<(String, String)>> {
        let slow = self.slow.lock().clone();
        if consumer.ends_with(&format!("@runner:{slow}")) {
            self.gate.acquire().await?.forget();
            anyhow::ensure!(!self.fail.load(Ordering::SeqCst), "roll secrets didn't answer");
        }
        Ok(vec![("DEPLOY_TOKEN".into(), "s3cret-staging-value".into())])
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
}

/// A claim whose start outlives its wait is given up and another runner claims the next attempt;
/// when the first start then ends, failing or not, it touches nothing of the attempt the second
/// runner holds: that one starts, runs and counts.
#[tokio::test]
async fn a_start_that_outlived_its_claim_never_ends_the_next_runners_attempt() {
    let w = world_with(&format!("{TOML}secrets = \"staging\"\n"), |c| {
        c.start_wait = Duration::from_secs(2);
        c.lease = Duration::from_secs(10);
    })
    .await;
    let (slow_token, quick_token) = (register(&w, "slow").await, register(&w, "quick").await);
    enable(&w, "slow", json!(["staging"])).await;
    enable(&w, "quick", json!(["staging"])).await;
    let runners = w.app.ok("GET", "/v1/code/owners/acme/ci/runners", None).await;
    let id_of = |name: &str| runners["runners"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string();
    let (slow_id, quick_id) = (id_of("slow"), id_of("quick"));
    let secrets = Arc::new(SlowSecrets { slow: parking_lot::Mutex::new(slow_id), gate: tokio::sync::Semaphore::new(0), fail: false.into() });
    let via = Arc::new(Via { secrets: Some(secrets.clone() as Arc<dyn code_control::SecretEnv>), ..Via::default() });
    let mut ws = link(&w, &slow_token).await;
    // Once the start fails (roll secrets didn't answer), once it succeeds: neither may end the
    // attempt the quick runner holds by then.
    for fails in [true, false] {
        secrets.fail.store(fails, Ordering::SeqCst);
        let checks = check_change(&w, &via, json!({ "src/lib": { "content": format!("fails {fails}") } }), true);
        // This check's job (the last one's may be offered again while it waited at attempt 1).
        let job = loop {
            let o = offer(&mut ws, 10).await.unwrap();
            if o["attempt"] == 1 {
                break o["job"].as_str().unwrap().to_string();
            }
        };
        // The slow runner's start waits on roll secrets past the claim's wait: given up.
        let (s, v) = call(&w, &slow_token, &job_url(&job, 1, "claim"), claim_body()).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
        // The quick runner claims the next attempt, and holds it before the slow start ends.
        let quick = {
            let (app, path, token) = (w.app.router.clone(), job_url(&job, 2, "claim"), quick_token.clone());
            tokio::spawn(async move {
                let req = Request::builder().method("POST").uri(path).header("authorization", format!("Bearer {token}")).body(Body::from(claim_body())).unwrap();
                let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
            })
        };
        for _ in 0..100 {
            let j = code_control::ci_runners::store::job(w.app.code.db.sql(), &job).unwrap().unwrap();
            if j.attempt == 2 && j.runner_id.as_deref() == Some(quick_id.as_str()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let j = code_control::ci_runners::store::job(w.app.code.db.sql(), &job).unwrap().unwrap();
        assert_eq!((j.attempt, j.runner_id.as_deref()), (2, Some(quick_id.as_str())), "the quick runner holds attempt 2");
        // The slow start ends now.
        secrets.gate.add_permits(1);
        let (s, start) = quick.await.unwrap();
        assert_eq!(s, StatusCode::OK, "the quick runner's attempt starts: {start}");
        assert_eq!(start["attempt"], 2);
        let (s, v) = call(&w, &quick_token, &format!("{}?seq=1", job_url(&job, 2, "output")), b"ok\n".to_vec()).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(ended(&w, &quick_token, &job, 2, 0).await.0, StatusCode::OK);
        let k = the(&checks.await.unwrap()).clone();
        assert_eq!(k.status, CheckStatus::Success, "fails {fails}: {k:?}");
        assert_eq!(run_record(&w, &k).await["runner"]["name"], "quick");
    }
}
