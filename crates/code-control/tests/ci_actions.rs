//! GitHub Actions on roll's machines (docs/code/ci-actions.md) against a fake GitHub (its App API and
//! its runner scale sets) and a machines service that only notes what it's asked for: the test
//! is each machine. The scale set protocol itself is `gh-scaleset`'s tests', the cache's
//! `ci-cache`'s.

mod common;

use async_trait::async_trait;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use code_control::agents::sandbox::{BackendError, BackendState, HourlyCost, SandboxBackend, SandboxSpec, Size, Tagged};
use code_control::ci_runners::actions::ActionsConfig;
use code_control::ci_runners::hosted::Backend;
use code_control::github::{self, Options};
use code_control::model::OwnerKind;
use code_control::Caller;
use code_github::{AppConfig, ClientOptions};
use common::App;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const ORG: u64 = 42;
const PERSON: u64 = 43;

/// What GitHub has: a scale set per label, each with its session's messages.
#[derive(Default)]
struct GitHub {
    base: String,
    sets: Vec<Value>,
    messages: Vec<(i64, i64, Value)>,
    statistics: BTreeMap<i64, Value>,
    runners: Vec<Value>,
    sent: i64,
    /// Where the App lacks the permission to add runners.
    refuses: bool,
}

type Shared = Arc<Mutex<GitHub>>;

impl GitHub {
    /// `assigned` jobs need a runner of `label` now, and what happened to some of them.
    fn tell(&mut self, label: &str, assigned: u32, jobs: Value) {
        let set = self.sets.iter().find(|s| s["name"] == label).unwrap()["id"].as_i64().unwrap();
        self.sent += 1;
        self.statistics.insert(set, json!({ "totalAssignedJobs": assigned }));
        let message = json!({ "messageId": self.sent, "messageType": "RunnerScaleSetJobMessages", "body": jobs.to_string(), "statistics": self.statistics[&set] });
        self.messages.push((set, self.sent, message));
    }

    fn session(&self, set: i64) -> Value {
        json!({ "sessionId": "11111111-1111-1111-1111-111111111111", "messageQueueUrl": format!("{}/queue/{set}?s=1", self.base),
                "messageQueueAccessToken": "queue", "statistics": self.statistics.get(&set).cloned().unwrap_or(json!({})) })
    }

    /// `None`: a long poll with nothing to say yet.
    fn answer(&mut self, method: &Method, uri: &Uri, body: &Value) -> Option<(u16, Value)> {
        let query = |name: &str| url::Url::parse(&format!("http://x{uri}")).unwrap().query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
        let path = uri.path();
        if let Some(rest) = path.strip_prefix("/queue/") {
            let (set, message) = rest.split_once('/').map_or((rest, None), |(s, m)| (s, Some(m)));
            let set: i64 = set.parse().unwrap();
            if *method == Method::DELETE {
                let id: i64 = message.unwrap().parse().unwrap();
                self.messages.retain(|(_, m, _)| *m != id);
                return Some((204, Value::Null));
            }
            let last: i64 = query("lastMessageId").map_or(0, |l| l.parse().unwrap());
            return self.messages.iter().find(|(s, id, _)| *s == set && *id > last).map(|(.., m)| (200, m.clone()));
        }
        if let Some(p) = path.strip_prefix("/tenant/_apis/runtime/runnerscalesets") {
            let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
            let id = segs.first().map(|s| s.parse::<i64>().unwrap());
            return Some(match (method.as_str(), &segs[..]) {
                ("GET", []) => {
                    let name = json!(query("name"));
                    let rows: Vec<Value> = self.sets.iter().filter(|s| s["name"] == name).cloned().collect();
                    (200, json!({ "count": rows.len(), "value": rows }))
                }
                ("POST", []) => {
                    let mut set = body.clone();
                    self.sent += 1;
                    set["id"] = json!(self.sent);
                    self.sets.push(set.clone());
                    (200, set)
                }
                ("DELETE", [_]) => {
                    self.sets.retain(|s| s["id"].as_i64() != id);
                    (204, Value::Null)
                }
                ("POST", [_, "sessions"]) | ("PATCH", [_, "sessions", _]) => (200, self.session(id.unwrap())),
                ("DELETE", [_, "sessions", _]) => (204, Value::Null),
                ("POST", [_, "generatejitconfig"]) => {
                    let runner = json!({ "id": 100 + self.runners.len(), "name": body["name"], "runnerScaleSetId": id });
                    self.runners.push(runner.clone());
                    (200, json!({ "runner": runner, "encodedJITConfig": format!("jit of {}", body["name"].as_str().unwrap()) }))
                }
                _ => panic!("no such route: {method} {path}"),
            });
        }
        let repo = |name: &str| json!({ "id": 5, "name": name, "full_name": format!("acme/{name}"), "default_branch": "main" });
        Some(match path {
            "/api/app/installations/42/access_tokens" => (201, json!({ "token": "ghs_org", "expires_at": "2099-01-01T00:00:00Z" })),
            "/api/orgs/acme/actions/runners/registration-token" if self.refuses => (403, json!({ "message": "Resource not accessible by integration" })),
            "/api/orgs/acme/actions/runners/registration-token" => (201, json!({ "token": "registration", "expires_at": "2099-01-01T00:00:00Z" })),
            "/api/actions/runner-registration" => {
                let claims = json!({ "exp": chrono::Utc::now().timestamp() + 3600 }).to_string();
                (200, json!({ "url": format!("{}/tenant/", self.base), "token": format!("e30.{}.c2ln", base64::prelude::BASE64_URL_SAFE_NO_PAD.encode(claims)) }))
            }
            "/api/repos/acme/app" => (200, repo("app")),
            "/api/repos/acme/app/actions/runs/77" => (200, json!({ "id": 77, "event": "push", "head_branch": "fix", "head_repository": repo("app"), "pull_requests": [] })),
            _ => (404, json!({ "message": "Not Found" })),
        })
    }
}

async fn serve(State(github): State<Shared>, method: Method, uri: Uri, _: HeaderMap, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    for _ in 0..3000 {
        let answer = github.lock().answer(&method, &uri, &body);
        if let Some((status, body)) = answer {
            let status = StatusCode::from_u16(status).unwrap();
            return if body.is_null() { status.into_response() } else { (status, axum::Json(body)).into_response() };
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    StatusCode::ACCEPTED.into_response()
}

/// The machines service, with every machine it has, and how many it has room for (0: any).
#[derive(Default)]
struct Machines(Mutex<BTreeMap<String, SandboxSpec>>, AtomicUsize);

#[async_trait]
impl SandboxBackend for Machines {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn hourly_cost(&self, _: &Size) -> HourlyCost {
        unreachable!("a job's price is roll CI's")
    }
    async fn create(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        assert_eq!(spec.account, "roll", "never a customer's machine on their bill");
        let (mut all, room) = (self.0.lock(), self.1.load(Ordering::SeqCst));
        if room > 0 && all.len() >= room {
            return Err(BackendError::NoRoom("no server has room".into()));
        }
        all.insert(spec.id.clone(), spec.clone());
        Ok(spec.id.clone())
    }
    async fn tagged(&self) -> Result<Vec<Tagged>, BackendError> {
        Ok(self.0.lock().keys().map(|id| Tagged { backend_id: id.clone(), sandbox_id: id.clone() }).collect())
    }
    async fn status(&self, _: &str) -> Result<BackendState, BackendError> {
        unreachable!()
    }
    async fn start(&self, _: &str) -> Result<(), BackendError> {
        unreachable!("one job, one boot")
    }
    async fn stop(&self, _: &str) -> Result<(), BackendError> {
        unreachable!("it's deleted")
    }
    async fn delete(&self, id: &str) -> Result<(), BackendError> {
        self.0.lock().remove(id);
        Ok(())
    }
}

/// roll billing, with nothing of Stripe's or the workspace's to ask.
struct Nobody;

#[async_trait]
impl roll_billing::stripe::Stripe for Nobody {
    async fn create_customer(&self, _: &str, _: &str) -> Result<String, roll_billing::stripe::StripeError> {
        unreachable!()
    }
    async fn checkout(&self, _: &roll_billing::stripe::Checkout) -> Result<String, roll_billing::stripe::StripeError> {
        unreachable!()
    }
    async fn portal(&self, _: &str, _: &str) -> Result<String, roll_billing::stripe::StripeError> {
        unreachable!()
    }
    async fn invoice_item(&self, _: &roll_billing::stripe::InvoiceItem) -> Result<String, roll_billing::stripe::StripeError> {
        unreachable!()
    }
    async fn final_invoice(&self, _: &roll_billing::stripe::FinalInvoice) -> Result<Option<String>, roll_billing::stripe::StripeError> {
        unreachable!()
    }
}

impl roll_billing::Directory for Nobody {
    fn org_id(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn internal(&self, _: &str) -> Result<Option<roll_billing::Internal>, String> {
        Ok(None)
    }
}

impl code_control::agents::sandbox::Namespaces for Nobody {
    fn owner(&self, _: &str) -> Result<String, String> {
        Ok("org_acme".into())
    }
    fn project(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn roll_own(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

struct World {
    a: App,
    github: Shared,
    machines: Arc<Machines>,
}

async fn world(f: impl FnOnce(&mut ActionsConfig)) -> World {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let github: Shared = Arc::new(Mutex::new(GitHub { base: base.clone(), ..Default::default() }));
    let app = Router::new().fallback(serve).with_state(github.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let machines = Arc::new(Machines::default());
    let mut cfg = ActionsConfig::new(Backend::External(machines.clone()), "https://api.roll.sh".into());
    cfg.tick = Duration::from_millis(50);
    f(&mut cfg);
    let a = common::app_with(|c| c.ci_actions = Some(cfg));
    let key = {
        use rsa::pkcs1::EncodeRsaPrivateKey;
        rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string()
    };
    let mut config = AppConfig::new(1, key, "hook-secret", "roll-test");
    config.api_base = format!("{base}/api");
    config.web_base = base;
    let client = ClientOptions { max_retries: 1, timeout: Duration::from_secs(10), ..Default::default() };
    github::enable(&a.code, config, Options { client, ..Default::default() }).unwrap();
    a.code.create_owner(&Caller::Admin, "acme", OwnerKind::Org, None).unwrap();
    let w = World { a, github, machines };
    w.bind(ORG, "acme", "Organization");
    w
}

impl World {
    fn bind(&self, installation: u64, account: &str, kind: &str) {
        let owner = self.a.code.owner_or_404("acme").unwrap().id;
        let sql = "INSERT INTO github_bindings (installation_id, owner_id, account, account_type, bound_by, bound_at) VALUES (?, ?, ?, ?, 'admin', 1)";
        self.a.code.db.sql().execute(sql, code_sql::params![installation as i64, owner, account, kind]).unwrap();
    }

    async fn turn(&self, on: bool) -> Value {
        self.a.ok("PUT", "/v1/code/owners/acme/ci/actions", Some(json!({ "on": on }))).await
    }

    async fn on(&self) {
        self.turn(true).await;
        self.until("its five sets", || (self.github.lock().sets.len() == 5).then_some(())).await;
    }

    async fn until<T>(&self, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn machines(&self, n: usize) -> Vec<SandboxSpec> {
        self.until(&format!("{n} machines"), || Some(self.machines.0.lock().values().cloned().collect::<Vec<_>>()).filter(|m| m.len() == n)).await
    }

    /// What machine `m` asks roll, with its own token.
    async fn asks(&self, m: &SandboxSpec, what: &str) -> (StatusCode, Value) {
        self.a.req("POST", &format!("/v1/code/ci/actions/machines/{}/{what}", m.id), None, Some(&m.env["ROLL_CI_ACTIONS_TOKEN"])).await
    }

    /// The name GitHub knows `m`'s runner by.
    async fn runner(&self, m: &SandboxSpec) -> String {
        let (s, v) = self.asks(m, "task").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["jit"].as_str().unwrap().strip_prefix("jit of ").unwrap().to_string()
    }

    async fn size(&self, label: &str) -> Value {
        let v = self.a.ok("GET", "/v1/code/owners/acme/ci/actions", None).await;
        v["sizes"].as_array().unwrap().iter().find(|s| s["label"] == label).unwrap().clone()
    }
}

fn job(kind: &str, runner: &str, started: chrono::DateTime<chrono::Utc>, ended: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    json!({ "messageType": kind, "runnerId": 100, "runnerName": runner, "result": "succeeded", "runnerRequestId": 1, "ownerName": "acme", "repositoryName": "app",
            "workflowRunId": 77, "runnerAssignTime": started, "finishTime": ended.unwrap_or_default() })
}

/// The whole of it: a job of a connected organisation gets a machine that is told GitHub's runner
/// config, may use its own branch's cache once GitHub said whose run it is, and is gone when the
/// job ends, its minutes counted from GitHub's word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_github_job_gets_a_machine_its_cache_and_a_bill() {
    let w = world(|_| {}).await;
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("billing.db")), "billing").unwrap();
    let stripe = roll_billing::StripeSetup { api: Arc::new(Nobody), webhook_secret: "whsec_test".into(), prices: BTreeMap::new() };
    let billing = roll_billing::Billing::open(db, roll_billing::Config::new(stripe, None, "https://roll.test"), Arc::new(Nobody), Arc::new(roll_billing::Alone)).unwrap();
    w.a.code.set_sandbox_billing(Arc::new(Nobody), Some(billing));
    let v = w.a.ok("GET", "/v1/code/owners/acme/ci/actions", None).await;
    assert_eq!((&v["available"], &v["organisations"][0]["on"], &v["sizes"][0]["nanos_per_minute"]), (&json!(true), &json!(false), &json!(600_000)), "{v}");
    assert_eq!(v["vcpu_limit"], 16, "the free plan's: {v}");
    w.on().await;
    assert_eq!(w.turn(true).await["organisations"][0]["on"], true);

    w.github.lock().tell("roll-4", 5, json!([]));
    // Its plan has room for four of the five.
    let m = w.machines(4).await.remove(0);
    assert_eq!((m.size.cpu, m.size.memory_gb), (4, 16));
    let runner = w.runner(&m).await;
    assert_eq!(w.a.req("POST", &format!("/v1/code/ci/actions/machines/{}/task", m.id), None, Some("rlca_0000")).await.0, StatusCode::UNAUTHORIZED);
    let cache = async |at: &str| {
        let req = axum::http::Request::post("/v1/code/ci/actions/cache/twirp/github.actions.results.api.v1.CacheService/CreateCacheEntry")
            .header("authorization", format!("Bearer {}", m.env["ROLL_CI_ACTIONS_TOKEN"]))
            .header("content-type", "application/json")
            .header(agent_proto::ci::CACHE_AT, at)
            .body(axum::body::Body::from(json!({ "key": "deps", "version": "v" }).to_string()))
            .unwrap();
        let r = w.a.send(req).await;
        (r.status(), serde_json::from_slice::<Value>(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap())
    };

    let started = chrono::Utc::now();
    w.github.lock().tell("roll-4", 1, json!([job("JobStarted", &runner, started, None)]));
    w.until("the job", || w.a.code.db.sql().query_row("SELECT scope FROM gh_runners WHERE state = 'busy'", (), |r| r.get::<_, Option<String>>(0)).ok().flatten().filter(|s| s.contains("refs/heads/fix") && s.contains("refs/heads/main"))).await;
    assert_eq!(w.size("roll-4").await["running"], 1);
    let now = w.a.ok("GET", "/v1/code/ci/repos", None).await;
    assert_eq!((&now["available"], &now["repos"][0]["repo"], &now["repos"][0]["owner"], &now["repos"][0]["running"]), (&json!(true), &json!("acme/app"), &json!("acme"), &json!(1)), "{now}");
    assert_eq!(now["accounts"], json!([{ "account": "acme", "owner": "acme", "on": true }]), "{now}");
    let (s, v) = cache("http://10.0.0.2:8000").await;
    assert_eq!((s, &v["ok"]), (StatusCode::OK, &json!(true)), "{v}");
    assert!(v["signed_upload_url"].as_str().unwrap().starts_with("http://10.0.0.2:8000/"), "its bytes go through its own machine: {v}");

    w.github.lock().tell("roll-4", 0, json!([job("JobCompleted", &runner, started, Some(chrono::Utc::now()))]));
    w.until("its machine gone", || (!w.machines.0.lock().contains_key(&m.id)).then_some(())).await;
    let (used, name): (i64, String) = w.a.code.db.sql().query_row("SELECT millicpu_ms, repo_name FROM ci_blocks", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert!(used > 0 && used % 4_000 == 0 && used < 4_000 * 20_000, "{used}");
    assert_eq!(name, "acme/app");
    let month = w.a.ok("GET", "/v1/code/ci/repos", None).await["repos"][0].clone();
    assert_eq!((&month["running"], &month["price_nanos"]), (&json!(0), &json!(roll_billing::ci::price(used, 1))), "{month}");
    assert_eq!(month["days"][0]["minutes"], month["minutes"], "one day so far: {month}");
    assert_eq!(cache("http://10.0.0.2:8000").await.0, StatusCode::UNAUTHORIZED, "its token went with it");
    assert_eq!(w.asks(&m, "done").await.0, StatusCode::UNAUTHORIZED);
}

/// Many jobs at once have as many machines, one booted ahead first; a cancelled job's is used by
/// the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_gets_a_machine_each_and_booted_ones_go_first() {
    let w = world(|c| c.spares = vec![(2, 1)]).await;
    let spare = w.machines(1).await.remove(0);
    w.on().await;
    w.github.lock().tell("roll", 150, json!([]));
    let all = w.machines(150).await;
    assert!(all.iter().any(|m| m.id == spare.id), "the booted one has a job");
    let mut names = std::collections::BTreeSet::new();
    for m in &all {
        names.insert(w.runner(m).await);
    }
    assert_eq!(names.len(), 150, "a runner each");
    // Half were cancelled before they started; as many more come.
    w.github.lock().tell("roll", 75, json!([]));
    tokio::time::sleep(Duration::from_millis(300)).await;
    w.github.lock().tell("roll", 150, json!([]));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.github.lock().runners.len(), 150, "nothing more was registered");
}

/// With roll's servers full, jobs wait at GitHub and the settings say so; the next one gets its machine
/// as soon as one ends, and a runner is registered only for a machine there is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_full_servers_jobs_wait_for_a_machine_to_end() {
    let w = world(|_| {}).await;
    w.on().await;
    w.machines.1.store(2, Ordering::SeqCst);
    w.github.lock().tell("roll", 5, json!([]));
    let two = w.machines(2).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while w.a.ok("GET", "/v1/code/owners/acme/ci/actions", None).await["waits_for_room"] != true {
        assert!(Instant::now() < deadline, "nothing says they wait");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    w.until("a runner for each machine", || (w.github.lock().runners.len() == 2).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(w.github.lock().runners.len(), 2, "tries that come to nothing register nobody");
    let runner = w.runner(&two[0]).await;
    let now = chrono::Utc::now();
    w.github.lock().tell("roll", 4, json!([job("JobCompleted", &runner, now, Some(now))]));
    let next = w.until("the next one's machine", || w.machines.0.lock().values().find(|m| two.iter().all(|t| t.id != m.id)).cloned()).await;
    w.runner(&next).await;
    assert!(w.machines.0.lock().len() <= 2);
}

/// While it's tried, it's there for the owners it's kept to and off for everyone else.
#[tokio::test(flavor = "multi_thread")]
async fn it_can_be_kept_to_some_owners() {
    let w = world(|c| c.only = Some(vec!["Acme".into()])).await;
    w.a.code.create_owner(&Caller::Admin, "globex", OwnerKind::Org, None).unwrap();
    let path = |owner: &str| format!("/v1/code/owners/{owner}/ci/actions");
    assert_eq!(w.a.ok("GET", &path("acme"), None).await["available"], true);
    let v = w.a.ok("GET", &path("globex"), None).await;
    assert_eq!(v["available"], false, "{v}");
    let (s, v) = w.a.req("PUT", &path("globex"), Some(json!({ "on": true })), None).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    w.on().await;
}

/// Off: GitHub has nothing of roll's any more, and machines no job took are gone. What GitHub refuses
/// is said where it's turned on, and a personal account is told why it can't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_it_off_takes_back_what_github_has() {
    let w = world(|_| {}).await;
    w.on().await;
    w.github.lock().tell("roll", 2, json!([]));
    w.machines(2).await;
    assert_eq!(w.turn(false).await["organisations"][0]["on"], false);
    w.until("nothing left at GitHub", || w.github.lock().sets.is_empty().then_some(())).await;
    w.machines(0).await;

    w.github.lock().refuses = true;
    w.until("the organisation forgotten", || (w.a.code.db.sql().query_row("SELECT COUNT(*) FROM gh_actions", (), |r| r.get::<_, i64>(0)).unwrap() == 0).then_some(())).await;
    w.turn(true).await;
    let said = w.until("GitHub's refusal", || w.a.code.db.sql().query_row("SELECT problem FROM gh_actions", (), |r| r.get::<_, Option<String>>(0)).ok().flatten()).await;
    assert!(said.contains("Self-hosted runners"), "{said}");

    w.bind(PERSON, "ada", "User");
    let (s, v) = w.a.req("PUT", "/v1/code/owners/acme/ci/actions", Some(json!({ "on": true, "installation_id": PERSON })), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
}
