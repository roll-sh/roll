//! Checks on roll's own machines (docs/code/ci-hosted.md) end to end but for the machines: the
//! real scheduler and link in roll code, the real runner (`ci_runner`, its fake engine) as each
//! machine's, and a machines service that makes one by starting a runner in this process.

use async_trait::async_trait;
use code_control::agents::sandbox::{BackendError, BackendState, HourlyCost, SandboxBackend, SandboxSpec, Size, Tagged};
use code_control::ci::RunLog;
use code_control::ci_runners::RunnerEnd;
use code_control::ci_runners::hosted::{Asked, Backend, HostedConfig, HostedJob, Place, store};
use code_control::model::{CheckStatus, OwnerKind, RepoRow};
use code_control::{Caller, Code, Config, Ran, Runner, Tree};
use parking_lot::Mutex;
use pg_storage::{Objects, StorageConfig};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const TOML: &str = "[checks.test]\nimage = \"busybox\"\nrun = \"echo $TOKEN $GREETING\"\nsecrets = \"staging\"\nenv = { GREETING = \"hi\" }\ncpus = 1\nmemory = 1024\n";
const SECRET: &str = "s3cr3t-staging-value";

/// The machines service: a machine is a runner in this process. Asleep, it runs on, and roll
/// refuses its link, as a woken machine's first tries are.
struct Machines {
    state: tempfile::TempDir,
    up: Mutex<HashMap<String, (SandboxSpec, tokio::task::AbortHandle)>>,
    made: AtomicUsize,
    woken: AtomicUsize,
    slept: AtomicUsize,
    /// The service fails.
    down: AtomicBool,
    /// vCPUs there's room for, and who sleeps and takes none.
    room: AtomicUsize,
    asleep: Mutex<HashSet<String>>,
}

impl Machines {
    fn start(&self, spec: &SandboxSpec) -> tokio::task::AbortHandle {
        let env = |k: &str| spec.env[k].clone();
        let cfg = ci_runner::Config {
            api: env("ROLL_API_URL"),
            token: env("ROLL_CI_RUNNER_TOKEN"),
            slots: 1,
            state: self.state.path().join(&spec.id),
            version: "test".into(),
            engine: ci_runner::Engine::Fake,
            watch: false,
            machine: Some(env("ROLL_CI_MACHINE")),
        };
        tokio::spawn(async move { ci_runner::up(cfg, |_| {}, std::future::pending()).await }).abort_handle()
    }

    /// A machine's server goes away with it.
    fn lose(&self, id: &str) {
        self.up.lock()[id].1.abort();
    }

    fn has_room(&self, vcpus: u32) -> Result<(), BackendError> {
        let asleep = self.asleep.lock();
        let used: u32 = self.up.lock().iter().filter(|(id, _)| !asleep.contains(*id)).map(|(_, (s, _))| s.size.cpu).sum();
        match (used + vcpus) as usize > self.room.load(Ordering::SeqCst) {
            true => Err(BackendError::NoRoom("no server has room".into())),
            false => Ok(()),
        }
    }

    fn counts(&self) -> (usize, usize, usize) {
        (self.made.load(Ordering::SeqCst), self.woken.load(Ordering::SeqCst), self.slept.load(Ordering::SeqCst))
    }
}

#[async_trait]
impl SandboxBackend for Machines {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn hourly_cost(&self, _: &Size) -> HourlyCost {
        unreachable!("a check's price is roll CI's")
    }
    async fn create(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(BackendError::Permanent("the service is failing".into()));
        }
        self.has_room(spec.size.cpu)?;
        assert_eq!(spec.account, "roll", "never a customer's machine on their bill");
        self.made.fetch_add(1, Ordering::SeqCst);
        let one = self.start(spec);
        self.up.lock().insert(spec.id.clone(), (spec.clone(), one));
        Ok(spec.id.clone())
    }
    async fn tagged(&self) -> Result<Vec<Tagged>, BackendError> {
        Ok(self.up.lock().keys().map(|id| Tagged { backend_id: id.clone(), sandbox_id: id.clone() }).collect())
    }
    async fn status(&self, _: &str) -> Result<BackendState, BackendError> {
        Ok(BackendState::Running)
    }
    async fn start(&self, id: &str) -> Result<(), BackendError> {
        let vcpus = self.up.lock()[id].0.size.cpu;
        self.has_room(vcpus)?;
        self.asleep.lock().remove(id);
        self.woken.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn stop(&self, _: &str) -> Result<(), BackendError> {
        unreachable!("it sleeps")
    }
    async fn sleep(&self, id: &str) -> Result<(), BackendError> {
        self.asleep.lock().insert(id.to_string());
        self.slept.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn delete(&self, id: &str) -> Result<(), BackendError> {
        if let Some((_, one)) = self.up.lock().remove(id) {
            one.abort();
        }
        Ok(())
    }
}

struct Secrets;

#[async_trait]
impl code_control::SecretEnv for Secrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        Ok(vec![("TOKEN".into(), SECRET.into())])
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
}

/// roll's own runner on this server, where a check goes when no machine is to be had.
#[derive(Default)]
struct Here(AtomicUsize);

#[async_trait]
impl code_preview::Isolation for Here {
    fn name(&self) -> &'static str {
        "here"
    }
    fn can(&self) -> code_preview::Can {
        code_preview::Can::NOTHING
    }
    async fn prepare(&self, _: &code_preview::Job, _: &std::path::Path) -> anyhow::Result<()> {
        Ok(())
    }
    async fn attach(&self, _: &str, tail: Arc<Mutex<code_preview::docker::Tail>>) -> anyhow::Result<i32> {
        self.0.fetch_add(1, Ordering::SeqCst);
        tail.lock().push(b"here\n");
        Ok(0)
    }
    async fn start(&self, _: &str, _: u16) -> anyhow::Result<std::net::SocketAddr> {
        anyhow::bail!("no previews here")
    }
    async fn running(&self, _: &str) -> bool {
        false
    }
    async fn remove(&self, _: &str) {}
    async fn release(&self, _: &str) {}
    async fn logs_tail(&self, _: &str, _: usize) -> String {
        String::new()
    }
    fn reach(&self, _: &str) -> String {
        String::new()
    }
    async fn oom_killed(&self, _: &str) -> bool {
        false
    }
    async fn remove_leftovers(&self, _: code_preview::Kind) {}
}

struct World {
    code: Arc<Code>,
    repo: RepoRow,
    machines: Arc<Machines>,
    here: Arc<Here>,
    runner: code_preview::CheckRunner,
    _dir: tempfile::TempDir,
}

async fn world(f: impl FnOnce(&mut HostedConfig)) -> World {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let machines = Arc::new(Machines { state: tempfile::tempdir().unwrap(), up: Mutex::default(), made: AtomicUsize::new(0), woken: AtomicUsize::new(0), slept: AtomicUsize::new(0), down: AtomicBool::new(false), room: AtomicUsize::new(usize::MAX), asleep: Mutex::default() });
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::local(dir.path().to_path_buf());
    config.ci_runners.lease = Duration::from_secs(3);
    let mut hosted = HostedConfig::new(Backend::External(machines.clone()), api);
    hosted.idle = Duration::from_millis(300);
    f(&mut hosted);
    config.ci_hosted = Some(hosted);
    let code = Code::open(config, Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap()).unwrap();
    let router = code_control::api::router(code.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    code.create_owner(&Caller::Admin, "acme", OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    land(&code, &repo, "one").await;
    let here = Arc::new(Here::default());
    let runner = code_preview::CheckRunner::new(here.clone(), 4).with_secrets(Arc::new(Secrets));
    World { code, repo, machines, here, runner, _dir: dir }
}

async fn land(code: &Code, repo: &RepoRow, n: &str) {
    let files = json!({ "message": "m", "files": { "roll.toml": { "content": TOML }, "src/n": { "content": n } } });
    code.land_api(repo, &Caller::Admin, &serde_json::from_value(files).unwrap(), None, false).await.unwrap();
}

impl World {
    /// The default branch's check `test`, through the real check runner.
    async fn check(&self, trusted: bool) -> Ran {
        let cs = self.code.head(&self.repo).unwrap().unwrap();
        let tree = Tree { code: &self.code, repo: &self.repo.id, cs, stage: code_control::Stage::Change, trusted };
        self.runner.run(&self.repo, None, &tree, &code_preview::runner::queued("test"), &RunLog::discard()).await.unwrap()
    }

    async fn ask(&self, environment: Option<&str>, cpus: f64) -> Asked {
        self.ask_for(&self.repo, environment, cpus, &|_| {}).await
    }

    async fn ask_for(&self, repo: &RepoRow, environment: Option<&str>, cpus: f64, waits: &(dyn Fn(Option<&'static str>) + Send + Sync)) -> Asked {
        let cs = self.code.head(repo).unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(60), self.code.ci_place(repo, environment, cpus, 1024, &cs, waits)).await.expect("an answer")
    }

    async fn place(&self, environment: Option<&str>, cpus: f64) -> Box<Place> {
        self.placed(self.ask(environment, cpus).await)
    }

    fn placed(&self, asked: Asked) -> Box<Place> {
        match asked {
            Asked::Placed(p) => p,
            Asked::Elsewhere => panic!("turned away"),
            Asked::OverPlan(n) => panic!("over a plan of {n}"),
        }
    }

    fn rows(&self) -> Vec<store::Machine> {
        store::of_repo(self.code.db.sql(), &self.repo.id).unwrap()
    }

    async fn all(&self, state: store::State) -> Vec<store::Machine> {
        until(&format!("every machine {state:?}: {:?}", self.rows()), || Some(self.rows()).filter(|r| !r.is_empty() && r.iter().all(|m| m.state == state))).await
    }
}

async fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn job(command: &str) -> HostedJob<'_> {
    HostedJob { check: "test", image: "busybox", command, watch: None, env: Vec::new(), secrets: Vec::new(), timeout: Duration::from_secs(20) }
}

/// The repo's own code runs on a machine made for it, its secrets masked; the machine sleeps
/// when it's done and is woken, not made again, for the next push. Code from outside the repo
/// never goes to one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_runs_on_a_machine_that_sleeps_and_wakes_and_outside_code_never_does() {
    let w = world(|_| {}).await;
    let ran = w.check(true).await;
    let said = ran.check.summary.clone().unwrap();
    assert_eq!(ran.check.status, CheckStatus::Success, "{said}");
    assert!(said.contains("echo *** hi") && !said.contains(SECRET), "{said}");
    assert!(ran.runner.is_none(), "it's roll's own run");
    assert_eq!(w.machines.counts().0, 1);
    w.all(store::State::Asleep).await;
    land(&w.code, &w.repo, "two").await;
    let ran = w.check(true).await;
    assert_eq!(ran.check.status, CheckStatus::Success, "{:?}", ran.check.summary);
    assert_eq!(w.machines.counts().0, 1, "woken, not made again");
    assert!(w.machines.counts().1 >= 1);
    assert_eq!(w.here.0.load(Ordering::SeqCst), 0);
    let ran = w.check(false).await;
    assert_eq!((ran.check.status, w.here.0.load(Ordering::SeqCst)), (CheckStatus::Success, 1), "{:?}", ran.check.summary);
}

/// Jobs waiting together share machines sized for them, never one of another secrets
/// environment, and the fullest one with room is filled first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_share_machines_of_their_own_environment() {
    let w = world(|c| c.idle = Duration::from_secs(60)).await;
    let six = futures::future::join_all((0..6).map(|_| w.place(None, 1.0))).await;
    let of = |p: &Place| p.machine().to_string();
    assert_eq!(w.rows().iter().map(|m| m.vcpus).sum::<u32>(), 8, "{:?}", w.rows());
    let staging = w.place(Some("staging"), 1.0).await;
    assert!(six.iter().all(|p| of(p) != of(&staging)));
    assert_eq!(w.rows().iter().map(|m| m.vcpus).sum::<u32>(), 12);
    let more = w.place(None, 2.0).await;
    assert!(six.iter().any(|p| of(p) == of(&more)), "the room left there is used first");
    assert_eq!(w.rows().iter().map(|m| m.vcpus).sum::<u32>(), 12, "{:?}", w.rows());
}

/// With no machine to be had, checks run on roll's own runner, and the next ones don't wait to
/// find out again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checks_run_elsewhere_when_no_machine_is_to_be_had() {
    let w = world(|_| {}).await;
    w.machines.down.store(true, Ordering::SeqCst);
    for n in 1..=2 {
        let ran = w.check(true).await;
        assert_eq!((ran.check.status, w.here.0.load(Ordering::SeqCst)), (CheckStatus::Success, n), "{:?}", ran.check.summary);
    }
    assert!(matches!(w.ask(None, 64.0).await, Asked::Elsewhere), "larger than any machine");
    until("nothing left behind", || w.rows().is_empty().then_some(())).await;
}

/// On full servers checks wait for their account's turn and say so, never elsewhere. One account's
/// long queue doesn't keep the room it has from another's single check, and gets it back after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_full_servers_accounts_take_turns() {
    let w = world(|c| c.idle = Duration::from_secs(60)).await;
    w.machines.room.store(8, Ordering::SeqCst);
    w.code.set_sandbox_billing(Arc::new(EachTheirOwn), None);
    w.code.create_owner(&Caller::Admin, "beta", OwnerKind::Org, None).unwrap();
    let beta = w.code.create_repo(&Caller::Admin, &json!({ "owner": "beta", "name": "api" })).await.unwrap();
    land(&w.code, &beta, "one").await;
    let held = [w.place(None, 4.0).await, w.place(None, 4.0).await];
    let more = futures::future::select_all([Box::pin(w.place(None, 4.0)), Box::pin(w.place(None, 4.0))]);
    let said = Mutex::new(Vec::new());
    let theirs = async {
        // After the queue there is already.
        tokio::time::sleep(Duration::from_secs(1)).await;
        w.placed(w.ask_for(&beta, None, 1.0, &|why| said.lock().extend(why)).await)
    };
    let let_go = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(said.lock().iter().any(|s| s.contains("busy")), "{:?}", said.lock());
        assert_eq!(w.machines.counts().0, 2);
        drop(held);
    };
    let ((_mine, _, mut rest), theirs, ()) = tokio::join!(more, theirs, let_go);
    let last = rest.remove(0);
    tokio::pin!(last);
    assert!(tokio::time::timeout(Duration::from_millis(1500), &mut last).await.is_err(), "each has one of the two");
    drop(theirs);
    last.await;
    assert_eq!(w.here.0.load(Ordering::SeqCst), 0);
}

/// A machine that goes away gives its job back as roll's failure, and is replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_machine_is_rolls_failure_and_is_replaced() {
    let w = world(|c| {
        c.idle = Duration::from_secs(60);
        c.wake_wait = Duration::from_secs(1);
    })
    .await;
    let place = w.place(None, 1.0).await;
    let first = place.machine().to_string();
    w.machines.lose(&first);
    let r = place.run(job("true"), &RunLog::discard(), &|_| {}).await;
    assert!(matches!(r.end, RunnerEnd::Couldnt { cause: code_control::Cause::Roll, .. }), "{:?}", r.end);
    let next = w.place(None, 1.0).await;
    assert_ne!(next.machine(), first);
    let r = next.run(job("exit 7"), &RunLog::discard(), &|_| {}).await;
    assert_eq!(r.end, RunnerEnd::Exited(7));
}

/// A machine's token opens its own jobs' trees and nothing else; a tree it holds is sent as what
/// changed since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_fetches_only_its_jobs_trees_and_only_what_changed() {
    let w = world(|c| c.idle = Duration::from_secs(60)).await;
    let big: String = (0..40_000u32).map(|n| format!("{}\n", n.wrapping_mul(2_654_435_761))).collect();
    let files = json!({ "message": "m", "files": { "big": { "content": big } } });
    w.code.land_api(&w.repo, &Caller::Admin, &serde_json::from_value(files).unwrap(), None, false).await.unwrap();
    let cs = |w: &World| code_control::cs_id(&w.code.head(&w.repo).unwrap().unwrap());
    let old = cs(&w);
    let first = w.place(None, 1.0).await;
    land(&w.code, &w.repo, "two").await;
    let new = cs(&w);
    let (api, token) = {
        let up = w.machines.up.lock();
        let spec = &up[first.machine()].0;
        (spec.env["ROLL_API_URL"].clone(), spec.env["ROLL_CI_RUNNER_TOKEN"].clone())
    };
    let get = async |path: String, token: &str| {
        let r = reqwest::Client::new().get(format!("{api}/v1/code/ci/machines/{}/{path}", first.machine())).bearer_auth(token).send().await.unwrap();
        let delta = r.headers().contains_key(agent_proto::ci::DELTA);
        (r.status().as_u16(), delta, r.bytes().await.unwrap())
    };
    let (s, delta, whole) = get(format!("trees/{old}"), &token).await;
    assert_eq!((s, delta), (200, false));
    assert_eq!(get(format!("trees/{old}"), "rlcm_other").await.0, 401);
    assert_eq!(get(format!("trees/{new}?have={old}"), &token).await.0, 404, "none of its jobs is on it");
    let _second = w.place(None, 1.0).await;
    let (s, delta, changed) = get(format!("trees/{new}?have={old}"), &token).await;
    assert_eq!((s, delta), (200, true));
    assert!(changed.len() * 20 < whole.len(), "{} of {}", changed.len(), whole.len());
}

/// Every owner an account of its own.
struct EachTheirOwn;

impl code_control::agents::sandbox::Namespaces for EachTheirOwn {
    fn owner(&self, owner_id: &str) -> Result<String, String> {
        Ok(format!("org_{owner_id}"))
    }
    fn project(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn roll_own(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// Whose account acme's checks are.
struct Acme;

impl code_control::agents::sandbox::Namespaces for Acme {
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

impl roll_billing::Directory for Acme {
    fn org_id(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

struct NoStripe;

#[async_trait]
impl roll_billing::stripe::Stripe for NoStripe {
    async fn create_customer(&self, _: &str, _: &str) -> Result<String, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
    async fn checkout(&self, _: &roll_billing::stripe::Checkout) -> Result<String, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
    async fn portal(&self, _: &str, _: &str) -> Result<String, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
    async fn invoice_item(&self, _: &roll_billing::stripe::InvoiceItem) -> Result<String, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
    async fn final_invoice(&self, _: &roll_billing::stripe::FinalInvoice) -> Result<Option<String>, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
}

/// An owner's machines never add up to more than its plan runs at once: a job past it waits for
/// room, and one that could never fit says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machines_stay_within_the_plan() {
    let w = world(|c| c.sizes = vec![4, 8, 16, 32]).await;
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(w._dir.path().join("billing.db")), "billing").unwrap();
    let stripe = roll_billing::StripeSetup { api: Arc::new(NoStripe), webhook_secret: "whsec_test".into(), prices: BTreeMap::new() };
    let billing = roll_billing::Billing::open(db, roll_billing::Config::new(stripe, None, "https://roll.test"), Arc::new(Acme), Arc::new(roll_billing::Alone)).unwrap();
    w.code.set_sandbox_billing(Arc::new(Acme), Some(billing));
    assert!(matches!(w.ask(None, 20.0).await, Asked::OverPlan(16)), "the free plan runs 16 at once");
    let mut held = futures::future::join_all((0..8).map(|_| w.place(None, 2.0))).await;
    assert_eq!(w.rows().iter().map(|m| m.vcpus).sum::<u32>(), 16, "{:?}", w.rows());
    let ninth = w.place(None, 2.0);
    tokio::pin!(ninth);
    assert!(tokio::time::timeout(Duration::from_millis(1500), &mut ninth).await.is_err(), "the plan is full");
    held.pop();
    ninth.await;
    assert_eq!(w.rows().iter().map(|m| m.vcpus).sum::<u32>(), 16, "{:?}", w.rows());
}
