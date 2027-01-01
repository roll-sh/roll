//! roll-hosted sandboxes (`src/agents/sandbox/`, docs/code/agents.md "Sandboxes"): the API, the
//! owner's reconciler and metering against a mock of roll's machines service (no real account), the
//! machine a sandbox gets (its token really opens the relay link), and the docker backend against
//! real Docker (skipped without it).

mod common;
#[path = "common/instances.rs"]
mod instances;
use instances::Instances;

use agent_proto::{DaemonFrame, Delta, Entity, RelayFrame, Reply, Stamped, TerminalId};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use code_control::agents::sandbox::docker::{Docker, DockerConfig, Runtime};
use code_control::agents::sandbox::machines::{Machines, MachinesConfig, list_price};
use code_control::agents::sandbox::{BackendConfig, BackendError, BackendImage, BackendState, EnvChange, ExternalBackend, HourlyCost, SandboxBackend, SandboxConfig, SandboxSpec, Seen, Size, Tier, default_sizes, machines_sizes};
use common::daemon::Daemon;
use common::{App, app_with};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ADMIN: &str = "admin-secret";
const SECRET_KEY: &str = "0123456789abcdef0123456789abcdef";

fn err(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": format!("mock {code}") } }))).into_response()
}

// ── roll with sandboxes on ──

struct World {
    a: App,
    url: String,
    /// The mock machines service the sandboxes are on (unused when the test brings a backend).
    mock: F,
    mock_url: String,
    owner: String,
    /// The sandbox config the app has (a second relay on the same database gets it too).
    config: SandboxConfig,
}

/// roll with sandboxes on a mock machines service (`f` may put in another backend).
async fn world(f: impl FnOnce(&mut SandboxConfig)) -> World {
    let (mock_url, mock) = fleet().await;
    let mut sc = SandboxConfig { backend: Some(BackendConfig::Machines(machines_config(&mock_url))), reconcile_every: Duration::from_millis(100), ..Default::default() };
    f(&mut sc);
    let config = sc.clone();
    let a = app_with(|c| {
        c.admin_token = Some(ADMIN.into());
        c.review.secret_key = Some(SECRET_KEY.into());
        c.sandboxes = sc;
        c.sandbox_preview_url = Some("https://roll.site".into());
    });
    for o in ["acme", "other"] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": o, "kind": "org" })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let (_, t) = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "me" })), Some(ADMIN)).await;
    let url = a.serve().await;
    a.code.start_sandboxes();
    World { a, url, mock, mock_url, owner: t["token"].as_str().unwrap().to_string(), config }
}

impl World {
    async fn req(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.a.req(method, path, body, Some(&self.owner)).await
    }

    async fn create(&self, body: Value) -> Value {
        let (s, v) = self.req("POST", "/v1/code/agents/acme/sandboxes", Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v
    }

    /// Create a sandbox as `user`, a signed-in person of acme's (rolld's gate signed them in): its
    /// id.
    async fn create_as(&self, user: &str, body: Value) -> String {
        let acme = self.a.code.owner_or_404("acme").unwrap().id;
        let mut req = axum::http::Request::builder().method("POST").uri("/v1/code/agents/acme/sandboxes").header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: user.into(), handle: user.into(), admin: false, code_owner: Some(acme), fresh_until: 0, session: "ses_1".into() });
        let r = self.a.send(req).await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let made: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
        made["sandbox"]["id"].as_str().unwrap().to_string()
    }

    /// Stop the sandbox, then start it again: it, running.
    async fn restart(&self, id: &str) -> Value {
        self.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/stop"), None).await;
        self.until(id, "stopped", status_is("stopped")).await;
        let (s, v) = self.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/start"), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        self.until(id, "running", status_is("running")).await
    }

    async fn sandbox(&self, id: &str) -> Option<Value> {
        let (s, v) = self.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["sandboxes"].as_array().unwrap().iter().find(|x| x["id"] == id).cloned()
    }

    /// Wait until the sandbox satisfies `f` (the reconciler looks every 100 ms).
    async fn until(&self, id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let s = self.sandbox(id).await.unwrap_or(Value::Null);
            if f(&s) {
                return s;
            }
            assert!(Instant::now() < deadline, "{what}: {s}");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    async fn machine(&self, id: &str) -> Option<Value> {
        let (_, v) = self.req("GET", "/v1/code/agents/acme/machines", None).await;
        v.as_array().unwrap().iter().find(|m| m["id"] == id).cloned()
    }

    /// A new sandbox, running: its id, its machine, and the machine token the service got.
    async fn running(&self) -> (String, String, String) {
        let made = self.create(json!({ "name": "box" })).await;
        let (id, machine) = (made["sandbox"]["id"].as_str().unwrap().to_string(), made["machine"]["id"].as_str().unwrap().to_string());
        self.until(&id, "running", status_is("running")).await;
        let token = self.mock.lock().creates.iter().find(|c| c["metadata"]["roll_sandbox"] == id.as_str()).unwrap()["env"]["ROLL_AGENT_TOKEN"].as_str().unwrap().to_string();
        (id, machine, token)
    }

    /// What the service says the sandbox's machine is doing (its `state`).
    fn instance(&self, sandbox: &str) -> String {
        self.mock.lock().of(sandbox).1["state"].as_str().unwrap().to_string()
    }

    /// Wait until its machine is `status`.
    async fn instance_is(&self, sandbox: &str, status: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.instance(sandbox) != status {
            assert!(Instant::now() < deadline, "its machine never became {status}");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    /// Running time metered this month, over every sandbox.
    async fn metered_ms(&self) -> i64 {
        let (_, usage) = self.req("GET", "/v1/code/agents/acme/sandboxes/usage", None).await;
        usage["totals"]["running_ms"].as_i64().unwrap()
    }

    async fn wait_online(&self, machine: &str, online: bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.machine(machine).await.unwrap()["online"] != online {
            assert!(Instant::now() < deadline, "the machine never became online={online}");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}

fn status_is(want: &'static str) -> impl Fn(&Value) -> bool {
    move |s| s["status"] == want
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_runs_from_create_to_delete() {
    let w = world(|_| {}).await;
    let (s, list) = w.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!((list["enabled"].as_bool(), list["local"].as_bool(), list["max"].as_u64(), list["sizes"][0]["name"].as_str()), (Some(true), Some(false), Some(5), Some("standard")));
    // A bot's sandbox home offers the CLIs the image carries, not signed in, and takes the
    // server's sizes (the first when none is named).
    let (_, opts) = w.req("GET", "/v1/code/agents/acme/bots/options", None).await;
    let home = opts["homes"].as_array().unwrap().iter().find(|h| h["home"]["kind"] == "sandbox").cloned().unwrap();
    let carried: Vec<_> = home["providers"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap(), p["auth"].as_str().unwrap())).collect();
    assert_eq!((home["home"]["size"].as_str(), carried), (Some("standard"), vec![("claude", "missing"), ("codex", "missing")]));
    let (s, v) = w.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "rev", "provider": "claude", "home": { "kind": "sandbox", "size": "small" } }))).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("no_home")), "{v}");
    let (s, v) = w.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "rev", "provider": "claude", "home": { "kind": "sandbox" } }))).await;
    assert_eq!((s, v["home"]["size"].as_str()), (StatusCode::CREATED, Some("standard")), "{v}");
    // A size's hour, running and asleep: the price only.
    let standard = json!({ "running": { "price_usd": 0.0066 }, "stopped": { "price_usd": 0.0008 } });
    assert_eq!(list["sizes"][0]["hourly"], standard);
    // Never where it runs, what it costs roll or a markup (the person's request).
    let leaks = |v: &Value| ["machines.roll.sh", "markup", "cost_usd", "backend"].into_iter().filter(|w| v.to_string().contains(w)).collect::<Vec<_>>();
    assert_eq!(leaks(&list), Vec::<&str>::new(), "{list}");

    let made = w.create(json!({ "name": "box", "size": "standard", "env": { "ANTHROPIC_API_KEY": "sk-ant-owner-key" } })).await;
    let text = made.to_string();
    assert!(!text.contains("sk-ant-owner-key") && !text.contains("rlm_"), "secrets never come back: {text}");
    let id = made["sandbox"]["id"].as_str().unwrap().to_string();
    let machine = made["machine"]["id"].as_str().unwrap().to_string();
    assert_eq!((made["sandbox"]["status"].as_str(), made["sandbox"]["machine"].as_str()), (Some("creating"), Some(machine.as_str())));
    assert_eq!(made["machine"]["sandbox"], json!({ "size": "standard", "tier": "shared", "status": "creating", "hourly": standard, "preview": format!("https://sbx-{}-{{port}}.roll.site", machine.strip_prefix("mch_").unwrap()) }));
    assert_eq!(leaks(&made), Vec::<&str>::new(), "{made}");

    // The reconciler makes its machine from roll's image, with the machine's token.
    let running = w.until(&id, "running", status_is("running")).await;
    assert_eq!(running["error"], Value::Null);
    let body = w.mock.lock().creates[0].clone();
    assert_eq!(body["image"], IMAGE);
    assert_eq!(body["size"], json!({ "vcpus": 2, "memory_mb": 4096, "disk_gb": 8 }));
    assert_eq!(body["metadata"]["roll_sandbox"].as_str(), Some(id.as_str()));
    let env = &body["env"];
    assert_eq!(env["ANTHROPIC_API_KEY"], "sk-ant-owner-key");
    assert_eq!((env["ROLL_API_URL"].as_str(), env["ROLL_AGENT_MACHINE"].as_str(), env["ROLL_AGENT_OWNER"].as_str()), (Some("https://api.roll.sh"), Some(machine.as_str()), Some("acme")));
    let token = env["ROLL_AGENT_TOKEN"].as_str().unwrap().to_string();
    assert!(token.starts_with("rlm_"));
    // Sealed until the backend had them, then dropped.
    let sealed: Option<String> = w.a.code.db.sql().query_row("SELECT sealed FROM agent_sandboxes WHERE id = ?", [&id], |r| r.get(0)).unwrap();
    assert_eq!(sealed, None);
    assert_eq!(w.machine(&machine).await.unwrap()["sandbox"]["status"], "running");
    // Running but never connected: not billed (a few looks go by).
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(w.metered_ms().await, 0, "billed before its daemon connected");

    // The token the sandbox got opens the relay link as its machine.
    let (_daemon, _) = Daemon::connect(&w.url, &token).await;
    assert_eq!(w.machine(&machine).await.unwrap()["online"], true);

    // Stop and start go to the service at once.
    let (s, stopped) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/stop"), None).await;
    assert_eq!((s, stopped["status"].as_str(), stopped["desired"].as_str()), (StatusCode::OK, Some("stopped"), Some("stopped")), "{stopped}");
    assert_eq!(w.instance(&id), "stopped");
    assert_eq!(w.machine(&machine).await.unwrap()["sandbox"]["status"], "stopped");
    let (s, started) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/start"), None).await;
    assert_eq!((s, started["status"].as_str()), (StatusCode::OK, Some("running")), "{started}");

    // Running time is metered, per month, at each look.
    let deadline = Instant::now() + Duration::from_secs(10);
    let usage = loop {
        let (s, usage) = w.req("GET", "/v1/code/agents/acme/sandboxes/usage", None).await;
        assert_eq!(s, StatusCode::OK, "{usage}");
        // Long enough to show as a price: a fifth of a second of a standard sandbox rounds to
        // nothing at the API's micro-dollar.
        if usage["totals"]["running_ms"].as_i64().unwrap_or(0) >= 200 && usage["totals"]["price_usd"].as_f64().unwrap_or(0.0) > 0.0 {
            break usage;
        }
        assert!(Instant::now() < deadline, "not metered: {usage}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let row = &usage["sandboxes"][0];
    assert_eq!((row["sandbox"].as_str(), row["size"].as_str()), (Some(id.as_str()), Some("standard")), "{usage}");
    assert_eq!(usage["totals"]["running_ms"], row["running_ms"]);
    assert!(row["price_usd"].as_f64().unwrap() > 0.0, "{usage}");
    assert_eq!(leaks(&usage), Vec::<&str>::new(), "{usage}");
    let (s, _) = w.req("GET", "/v1/code/agents/acme/sandboxes/usage?month=1999-01", None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = w.req("GET", "/v1/code/agents/acme/sandboxes/usage?month=January", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Delete: its machine at the service, its machine here (its link closes) and the sandbox are gone.
    let (s, _) = w.req("DELETE", &format!("/v1/code/agents/acme/sandboxes/{id}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(w.mock.lock().machines.is_empty());
    assert!(w.machine(&machine).await.is_none());
    assert!(w.sandbox(&id).await.is_none());
    for (m, p) in [("DELETE", format!("/v1/code/agents/acme/sandboxes/{id}")), ("POST", format!("/v1/code/agents/acme/sandboxes/{id}/start"))] {
        assert_eq!(w.req(m, &p, None).await.0, StatusCode::NOT_FOUND, "{m} {p}");
    }
    // Its running time stays on the bill.
    let (_, usage) = w.req("GET", "/v1/code/agents/acme/sandboxes/usage", None).await;
    assert!(usage["totals"]["running_ms"].as_i64().unwrap() >= 200);
    // The service never saw anything but its own key on its own API.
    assert!(w.mock.lock().calls.iter().all(|(c, _)| c.contains("/v1/machines")));
}

/// Temporary machines (docs/code/agents.md, "Roles"): one made temporary with its sandbox is told
/// about before it goes, then deleted with its sandbox; Keep clears another's lifetime, so it
/// stays; and a computer hosting the gateway isn't unlinked past its time: it waits, and its
/// owner is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn temporary_machines_expire_keep_or_wait() {
    let w = world(|_| {}).await;
    w.a.code.set_expiry_every(Duration::from_millis(50));
    let soon = || json!({ "at": code_sql::now_ms() + 1500 });
    let made = w.create(json!({ "name": "scratch", "role": "temporary", "color": "lime", "temporary": soon() })).await;
    let (gone, gone_machine) = (made["sandbox"]["id"].as_str().unwrap().to_string(), made["machine"]["id"].as_str().unwrap().to_string());
    assert_eq!(made["machine"]["appearance"], json!({ "color": "lime", "role": "temporary" }));
    assert!(made["machine"]["temporary"]["expires_at"].as_u64().is_some(), "{made}");
    // Made outside the warn window (an hour), so no notice is due before it's kept.
    let kept = w.create(json!({ "name": "kept", "temporary": { "at": code_sql::now_ms() + 3_660_000 } })).await;
    let (kept, kept_machine) = (kept["sandbox"]["id"].as_str().unwrap().to_string(), kept["machine"]["id"].as_str().unwrap().to_string());
    let (s, v) = w.req("PATCH", &format!("/v1/code/agents/acme/machines/{kept_machine}"), Some(json!({ "temporary": null }))).await;
    assert_eq!((s, v.get("temporary")), (StatusCode::OK, None), "Keep: {v}");
    let (s, v) = w.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "studio" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let studio = v["machine"]["id"].as_str().unwrap().to_string();
    let plan = json!({ "host": studio, "urls": [{ "label": "Tailscale", "url": "http://gw.tailnet:8790" }], "fallback": true, "acknowledged_at": 1_700_000_000_000u64 });
    assert_eq!(w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan)).await.0, StatusCode::OK);
    assert_eq!(w.req("PATCH", &format!("/v1/code/agents/acme/machines/{studio}"), Some(json!({ "temporary": soon() }))).await.0, StatusCode::OK);

    w.until(&gone, "deleted when its time came", |s| s.is_null() || s["status"] == "deleting").await;
    assert_eq!(w.machine(&gone_machine).await, None);
    let deadline = Instant::now() + Duration::from_secs(10);
    let studio_row = loop {
        let m = w.machine(&studio).await.expect("a computer hosting the gateway stays");
        if m["temporary"]["waiting"].is_string() {
            break m;
        }
        assert!(Instant::now() < deadline, "never waited: {m}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert_eq!(studio_row["temporary"]["waiting"], "it hosts the model gateway");
    assert!(w.machine(&kept_machine).await.is_some() && w.sandbox(&kept).await.is_some(), "kept");
    // Each notice is kept after the step it tells of was claimed: wait for them.
    let wanted = ["scratch goes in an hour", "scratch was deleted", "studio is past its lifetime"];
    let deadline = Instant::now() + Duration::from_secs(10);
    let titles: Vec<String> = loop {
        let (_, notices) = w.req("GET", "/v1/code/agents/acme/automations/notices", None).await;
        let titles: Vec<String> = notices.as_array().unwrap().iter().filter_map(|n| n["title"].as_str().map(str::to_string)).collect();
        if wanted.iter().all(|t| titles.iter().any(|x| x == t)) {
            break titles;
        }
        assert!(Instant::now() < deadline, "notices: {titles:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert!(!titles.iter().any(|t| t.starts_with("kept")), "{titles:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creates_are_retried_adopted_or_failed_and_limits_hold() {
    let w = world(|c| c.max_per_owner = 3).await;
    // Bad input first.
    for body in [json!({ "size": "huge" }), json!({ "env": { "ROLL_AGENT_TOKEN": "x" } }), json!({ "env": "x" }), json!({ "name": "" })] {
        let (s, v) = w.req("POST", "/v1/code/agents/acme/sandboxes", Some(body.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}: {v}");
    }

    // No capacity, then capacity: created on a later look, the error cleared.
    w.mock.lock().on_create = vec![no_capacity(), no_capacity()];
    let a = w.create(json!({ "name": "a" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    let seen = w.until(&a, "a retried create", |s| s["status"] == "running").await;
    assert_eq!(seen["error"], Value::Null);
    assert!(w.mock.lock().creates.len() >= 3);

    // The answer of a create was lost: the instance is found by roll's id, not made twice.
    w.mock.lock().lose_answers = 1;
    let b = w.create(json!({ "name": "b" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&b, "an adopted machine", status_is("running")).await;
    let n = w.mock.lock().machines.values().filter(|m| m["metadata"]["roll_sandbox"] == b.as_str()).count();
    assert_eq!(n, 1);

    // A create the service refuses fails, and isn't tried again; its owner reads roll's words,
    // never the service's (they go to the log).
    w.mock.lock().on_create = vec![refused()];
    let c = w.create(json!({ "name": "c" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    let failed = w.until(&c, "a failed create", status_is("failed")).await;
    assert_eq!(failed["error"], "Its host refused that. Try again later, or delete it and make another.");
    let creates = w.mock.lock().creates.len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.mock.lock().creates.len(), creates);

    // At the limit (3, failed ones count until deleted).
    let (s, v) = w.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    // Deleting the failed one (the service never had it) frees a place.
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/sandboxes/{c}"), None).await.0, StatusCode::NO_CONTENT);
    let d = w.create(json!({ "name": "d" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&d, "d running", status_is("running")).await;

    // Always on: a machine that stopped on its own is started again.
    let (m_a, _) = w.mock.lock().of(&a);
    {
        let mut f = w.mock.lock();
        let m = f.machines.get_mut(&m_a).unwrap();
        (m["state"], m["desired"]) = (json!("stopped"), json!("stopped"));
    }
    w.instance_is(&a, "running").await;
    // The service losing its machine fails the sandbox.
    w.mock.lock().machines.remove(&m_a);
    let lost = w.until(&a, "a lost instance", status_is("failed")).await;
    assert_eq!(lost["error"], "It stopped working on its host. Delete it and make another.");

    // Removing a sandbox's machine (from the machines list) deletes the sandbox.
    let bm = w.sandbox(&b).await.unwrap()["machine"].as_str().unwrap().to_string();
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/machines/{bm}"), None).await.0, StatusCode::NO_CONTENT);
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.sandbox(&b).await.is_some() || w.mock.lock().machines.values().any(|m| m["metadata"]["roll_sandbox"] == b.as_str()) {
        assert!(Instant::now() < deadline, "the sandbox outlived its machine");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// A create whose answer was lost never leaves a paid instance behind: the sweep deletes what
/// the service holds for a sandbox that was deleted meanwhile (its machine already revoked), one that
/// failed before it was made, and a second instance of a sandbox that has one. Instances roll
/// didn't make, or tagged with a sandbox this server doesn't know, are left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sweep_deletes_instances_no_sandbox_stands_for() {
    let w = world(|_| {}).await;
    let stray = |w: &World, id: &str, sandbox: Option<&str>| {
        let mut m = w.mock.lock();
        let metadata = sandbox.map_or(json!({}), |s| json!({ "roll_sandbox": s }));
        m.machines.insert(id.into(), json!({ "id": id, "state": "running", "desired": "running", "image": IMAGE, "metadata": metadata }));
    };
    let held = |w: &World, id: &str| w.mock.lock().machines.contains_key(id);

    // Deleted before the service had made it (no capacity all along), then its create shows up.
    w.mock.lock().on_create = vec![no_capacity(); 1000];
    let gone = w.create(json!({ "name": "gone" })).await;
    let (gone_id, gone_machine) = (gone["sandbox"]["id"].as_str().unwrap().to_string(), gone["machine"]["id"].as_str().unwrap().to_string());
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/sandboxes/{gone_id}"), None).await.0, StatusCode::NO_CONTENT);
    assert!(w.machine(&gone_machine).await.is_none(), "its machine (and token) went with it");
    stray(&w, "m_late1", Some(&gone_id));
    // Failed before it was made, then its create shows up.
    w.mock.lock().on_create = vec![refused()];
    let failed = w.create(json!({ "name": "failed" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&failed, "a failed create", status_is("failed")).await;
    stray(&w, "m_late2", Some(&failed));
    // Running, plus a second instance of it.
    w.mock.lock().on_create = vec![];
    let ok = w.create(json!({ "name": "ok" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&ok, "running", status_is("running")).await;
    let (real, _) = w.mock.lock().of(&ok);
    stray(&w, "m_twin", Some(&ok));
    // Not roll's, and not this server's.
    stray(&w, "m_mine", None);
    stray(&w, "m_else", Some("sbx_from_another_deployment"));

    assert_eq!(w.a.code.sweep_sandboxes().await, 3);
    for id in ["m_late1", "m_late2", "m_twin"] {
        assert!(!held(&w, id), "{id} outlived the sweep");
    }
    for id in [real.as_str(), "m_mine", "m_else"] {
        assert!(held(&w, id), "{id} was swept");
    }
    assert_eq!(w.a.code.sweep_sandboxes().await, 0, "nothing more to do");
    assert_eq!(w.sandbox(&ok).await.unwrap()["status"], "running");
}

/// A sandbox made on a backend this server no longer runs (agent37's, before roll's machines) is
/// never sent to the one it runs now: it's failed in roll's words, and deleting it forgets it
/// without asking the service to delete what isn't its.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_from_a_backend_no_longer_run_fails_and_can_be_deleted() {
    let w = world(|_| {}).await;
    let (id, machine, _) = w.running().await;
    let (mid, _) = w.mock.lock().of(&id);
    w.a.code.db.sql().execute("UPDATE agent_sandboxes SET backend = 'agent37' WHERE id = ?", [&id]).unwrap();
    let calls = w.mock.lock().calls.len();
    let failed = w.until(&id, "failed", status_is("failed")).await;
    assert_eq!(failed["error"], "It stopped working on its host. Delete it and make another.");
    assert!(!failed.to_string().contains("agent37"), "{failed}");
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/sandboxes/{id}"), None).await.0, StatusCode::NO_CONTENT);
    assert!(w.sandbox(&id).await.is_none() && w.machine(&machine).await.is_none());
    let asked: Vec<String> = w.mock.lock().calls[calls..].iter().map(|(c, _)| c.clone()).filter(|c| c.contains(&mid)).collect();
    assert_eq!(asked, Vec::<String>::new(), "the service was asked about a sandbox it isn't running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sandboxes_need_a_backend_and_a_server_secret() {
    // Off: listing works, creating is a 503.
    let a = app_with(|c| c.admin_token = Some(ADMIN.into()));
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), Some(ADMIN)).await;
    let (s, v) = a.req("GET", "/v1/code/agents/acme/sandboxes", None, Some(ADMIN)).await;
    assert_eq!((s, &v["sandboxes"], &v["enabled"]), (StatusCode::OK, &json!([]), &json!(false)));
    assert_eq!(a.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({})), Some(ADMIN)).await.0, StatusCode::SERVICE_UNAVAILABLE);
    // On without ROLL_SECRET_KEY: nothing to seal the token with.
    let (url, _fleet) = fleet().await;
    let a = app_with(|c| {
        c.admin_token = Some(ADMIN.into());
        c.review.secret_key = None;
        c.sandboxes.backend = Some(BackendConfig::Machines(machines_config(&url)));
    });
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), Some(ADMIN)).await;
    let (s, v) = a.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({})), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("ROLL_SECRET_KEY"));
}

/// roll secrets as it answers a person: `usr_ada` may reveal acme's development (project
/// `prj_acme`, `DATABASE_URL`) until `removed`, nobody else may.
#[derive(Default)]
struct Reveals {
    /// `consumer by` of every ask that reached it.
    asked: Mutex<Vec<String>>,
    /// `usr_ada` was taken off the project.
    removed: std::sync::atomic::AtomicBool,
    /// `DATABASE_URL` was rotated to this.
    rotated: Mutex<Option<String>>,
    /// Keys of development that don't resolve for an untrusted read now, and why.
    unresolved: Mutex<Vec<(String, String)>>,
}

impl Reveals {
    fn database_url(&self) -> String {
        self.rotated.lock().clone().unwrap_or_else(|| "postgres://dev-only".into())
    }
}

#[async_trait::async_trait]
impl code_control::SecretEnv for Reveals {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("not in this test")
    }
    async fn for_owner(&self, _: &str, project: &str, environment: &str, consumer: &str, who: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        let by = who.user.map(|u| u.user.clone()).or(who.operator.then(|| "operator".to_string())).unwrap_or_default();
        self.asked.lock().push(format!("{consumer} {by}"));
        match (by.as_str(), project, environment) {
            ("usr_ada", "acme", "development") => Ok(code_control::Revealed { by, project: "prj_acme".into(), values: vec![("DATABASE_URL".into(), self.database_url())] }),
            _ => Err(code_control::Refused(format!("{by} may not reveal {environment}")).into()),
        }
    }
    async fn still_reveals(&self, by: &str, source: Option<(&str, &str)>) -> anyhow::Result<()> {
        if by == "usr_ada" && source == Some(("prj_acme", "development")) && !self.removed.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        Err(code_control::Refused(format!("{by} may no longer reveal development")).into())
    }
    async fn reveal_as(&self, by: &str, project: &str, environment: &str, _: &str) -> anyhow::Result<code_control::Reread> {
        if (by, project, environment) == ("usr_ada", "prj_acme", "development") && !self.removed.load(std::sync::atomic::Ordering::SeqCst) {
            let unresolved = self.unresolved.lock().clone();
            let values = if unresolved.iter().any(|(k, _)| k == "DATABASE_URL") { vec![] } else { vec![("DATABASE_URL".into(), self.database_url())] };
            return Ok(code_control::Reread { values, unresolved });
        }
        Err(code_control::Refused(format!("{by} may no longer reveal development")).into())
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(vec![])
    }
}

/// Managing the owner isn't revealing a project's values: `secrets` copies an environment into a
/// sandbox only for someone roll secrets lets reveal it, and the sandbox names them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_gets_secrets_only_from_someone_who_may_reveal_them() {
    let w = world(|_| {}).await;
    let secrets = Arc::new(Reveals::default());
    w.a.code.set_secret_env(secrets.clone());
    let body = json!({ "name": "box", "secrets": { "project": "acme", "environment": "development" } });
    let acme = w.a.code.owner_or_404("acme").unwrap().id;
    // A session of acme's (rolld's gate signed them in), as `user`.
    let as_person = |user: &str| {
        let mut req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/code/agents/acme/sandboxes")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: user.into(), handle: user.into(), admin: false, code_owner: Some(acme.clone()), fresh_until: 0, session: "ses_1".into() });
        req
    };
    let answer = |r: axum::response::Response| async move {
        let s = r.status();
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        (s, serde_json::from_slice::<Value>(&b).unwrap())
    };

    // acme's owner token, a person who can't reveal development: 403, and nothing made.
    let (s, v) = w.req("POST", "/v1/code/agents/acme/sandboxes", Some(body.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, v) = answer(w.a.send(as_person("usr_bob")).await).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("may not reveal development"), "{v}");
    // An agent token never manages the owner, so roll secrets isn't even asked.
    w.a.bot("acme", "bot", &[], Some(ADMIN)).await;
    let (_, agent) = w.a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "agent:bot" })), Some(ADMIN)).await;
    let (s, _) = w.a.req("POST", "/v1/code/agents/acme/sandboxes", Some(body.clone()), agent["token"].as_str()).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(secrets.asked.lock().len(), 2, "{:?}", secrets.asked.lock());
    assert_eq!(w.req("GET", "/v1/code/agents/acme/sandboxes", None).await.1["sandboxes"], json!([]));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(w.mock.lock().creates.is_empty(), "a refused sandbox reached the backend");

    // Someone who may: the values reach the sandbox, and it names who copied them.
    let (s, made) = answer(w.a.send(as_person("usr_ada")).await).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    assert!(!made.to_string().contains("postgres://dev-only"), "{made}");
    let id = made["sandbox"]["id"].as_str().unwrap().to_string();
    assert_eq!(made["sandbox"]["secrets_by"], "usr_ada");
    assert_eq!(secrets.asked.lock().last().unwrap(), &format!("sandbox:{id} usr_ada"));
    w.until(&id, "running", status_is("running")).await;
    assert_eq!(w.mock.lock().creates[0]["env"]["DATABASE_URL"], "postgres://dev-only");
}

// ── sleep and wake ──

/// The idle window in these tests.
const IDLE: Duration = Duration::from_millis(800);

/// A thread's record as its daemon sends it.
fn thread_record(id: &str, status: &str) -> Entity {
    let pending = if status == "waiting" { 1 } else { 0 };
    serde_json::from_value(json!({
        "kind": "thread", "id": id, "project": "prj_1", "title": "work", "provider": "codex", "model": null,
        "runtime_mode": "ask", "interaction_mode": "default", "cwd": "/home/roll/x", "status": status,
        "run_count": 1, "pending_requests": pending, "created_at": 1, "updated_at": 1
    }))
    .unwrap()
}

fn message(id: &str) -> Value {
    json!({ "id": id, "command": { "type": "message.send", "thread": "thr_1", "text": "go on" } })
}

/// A sandbox stays up while a thread on it runs, sleeps a window after it only waits on its
/// user (asleep at the service, metering ended, its records still there), and a command wakes it:
/// held until the daemon connects again, then delivered once. Terminal traffic keeps it up too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_sandbox_sleeps_and_a_command_wakes_it() {
    let w = world(|c| c.idle_stop = IDLE).await;
    // Its daemon reports the running thread while its machine is still being made, so the
    // window can't run out during the test's own setup.
    w.mock.lock().hold_creating = true;
    let made = w.create(json!({ "name": "box" })).await;
    let (id, machine) = (made["sandbox"]["id"].as_str().unwrap().to_string(), made["machine"]["id"].as_str().unwrap().to_string());
    let deadline = Instant::now() + Duration::from_secs(10);
    let token = loop {
        let t = w.mock.lock().creates.iter().find(|c| c["metadata"]["roll_sandbox"] == id.as_str()).map(|c| c["env"]["ROLL_AGENT_TOKEN"].as_str().unwrap().to_string());
        if let Some(t) = t {
            break t;
        }
        assert!(Instant::now() < deadline, "the service never got the create");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    d.upsert(vec![Stamped { seq: 1, entity: thread_record("thr_1", "running") }]).await;
    for m in w.mock.lock().machines.values_mut().filter(|m| m["metadata"]["roll_sandbox"] == id.as_str()) {
        m["state"] = json!("running");
    }
    w.until(&id, "running", status_is("running")).await;
    tokio::time::sleep(IDLE * 3).await;
    let s = w.sandbox(&id).await.unwrap();
    assert_eq!((s["status"].as_str(), s["desired"].as_str(), &s["stopped_reason"]), (Some("running"), Some("running"), &Value::Null), "a running thread keeps it up: {s}");

    // Only waiting on its user is idle: asked to wait, not working.
    d.upsert(vec![Stamped { seq: 2, entity: thread_record("thr_1", "waiting") }]).await;
    let waited = Instant::now();
    let asleep = w.until(&id, "asleep", status_is("stopped")).await;
    assert!(waited.elapsed() >= IDLE / 2, "slept {:?} after the thread stopped running", waited.elapsed());
    assert_eq!((asleep["desired"].as_str(), asleep["stopped_reason"].as_str()), (Some("asleep"), Some("idle")), "{asleep}");
    assert_eq!(w.instance(&id), "sleeping");
    assert_eq!(w.machine(&machine).await.unwrap()["sandbox"]["stopped_reason"], "idle");
    // The service checkpointed it: the daemon goes away.
    drop(d);
    w.wait_online(&machine, false).await;
    // Metering ended at the stop.
    let metered = w.metered_ms().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(w.metered_ms().await, metered, "no running time while asleep");
    // Nothing's lost: the thread still shows, waiting.
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None).await;
    let t = state["entities"].as_array().unwrap().iter().find(|e| e["entity"]["id"] == "thr_1").cloned().unwrap();
    assert_eq!(t["entity"]["status"], "waiting");

    // A command wakes it: starting at once on the stream, held until the daemon is back.
    let w = Arc::new(w);
    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let send = {
        let (w, path) = (w.clone(), path.clone());
        tokio::spawn(async move { w.req("POST", &path, Some(message("wake-1"))).await })
    };
    let woken = w.until(&id, "woken", |s| s["desired"] == "running").await;
    assert!(["starting", "running"].contains(&woken["status"].as_str().unwrap()), "{woken}");
    assert_eq!(woken["stopped_reason"], Value::Null);
    w.instance_is(&id, "running").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!send.is_finished(), "held until the daemon connects");
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    match d.recv().await {
        Some(RelayFrame::Command { id, .. }) => assert_eq!(id, "wake-1"),
        other => panic!("expected the command, got {other:?}"),
    }
    d.send(&DaemonFrame::Reply { id: "wake-1".into(), result: Reply::Created { id: "run_2".into() } }).await;
    assert_eq!(send.await.unwrap(), (StatusCode::OK, json!({ "type": "created", "id": "run_2" })));
    tokio::time::timeout(Duration::from_millis(300), d.recv()).await.expect_err("sent once");
    // The wake counts as activity: it doesn't go straight back to sleep.
    assert_eq!(w.sandbox(&id).await.unwrap()["status"], "running");
    // Terminal output (a provider login) keeps it up past a window; silence puts it to sleep.
    for _ in 0..6 {
        d.send(&DaemonFrame::Delta { delta: Delta::Terminal { terminal: TerminalId("term_1".into()), data: "aGk=".into() } }).await;
        tokio::time::sleep(IDLE / 4).await;
    }
    assert_eq!(w.sandbox(&id).await.unwrap()["status"], "running", "up while its terminal talks");
    // So does a command run on it from outside, for as long as it goes on.
    let using = |runs| DaemonFrame::Usage { usage: agent_proto::MachineUsage { cpu: 90, memory: None, disk: None, cleared: None, ports: Vec::new(), runs } };
    for _ in 0..6 {
        d.send(&using(1)).await;
        tokio::time::sleep(IDLE / 4).await;
    }
    assert_eq!(w.sandbox(&id).await.unwrap()["status"], "running", "up while a command runs");
    // What its machine is using, said all the while, keeps nothing up.
    let mut usage = tokio::time::interval(IDLE / 4);
    // (Going to sleep closes its link a moment before it shows asleep.)
    let asleep = w.until(&id, "asleep again", |s| s["stopped_reason"] == "idle");
    tokio::pin!(asleep);
    loop {
        tokio::select! {
            _ = &mut asleep => break,
            _ = usage.tick() => {
                d.try_send(&using(0)).await;
            }
        }
    }
}

/// A relay that starts (a restart, or another node taking the owner's agents over) doesn't know
/// what the last one saw since the last durable write: nothing sleeps sooner than one window
/// after it starts, however old the sandbox's last activity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_relay_waits_a_whole_window_before_a_sandbox_sleeps() {
    // The first relay keeps sandboxes up.
    let w = world(|c| c.idle_stop = Duration::ZERO).await;
    let (id, _, _) = w.running().await;
    w.a.code.db.sql().execute("UPDATE agent_sandboxes SET last_active_at = 1 WHERE id = ?", [&id]).unwrap();
    let window = Duration::from_millis(1500);
    let mut sc = w.config.clone();
    sc.idle_stop = window;
    let second = common::open_in(w.a.dir.path(), |c| {
        c.review.secret_key = Some(SECRET_KEY.into());
        c.sandboxes = sc;
    });
    let started = Instant::now();
    second.start_sandboxes();
    tokio::time::sleep(window / 2).await;
    assert_eq!(w.sandbox(&id).await.unwrap()["status"], "running", "not within a window of the start");
    w.until(&id, "asleep", |s| s["stopped_reason"] == "idle").await;
    assert!(started.elapsed() >= window, "slept {:?} after the start", started.elapsed());
}

/// A command to a sandbox its owner stopped starts it too; one whose daemon doesn't connect in
/// time answers a clear `machine_offline` (the same id goes through once it's up); a sandbox
/// being deleted never wakes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waking_times_out_clearly_and_deleted_sandboxes_never_wake() {
    let w = world(|c| c.wake_timeout = Duration::from_millis(700)).await;
    let (id, machine, token) = w.running().await;
    let (s, stopped) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/stop"), None).await;
    assert_eq!((s, stopped["status"].as_str(), stopped["stopped_reason"].as_str()), (StatusCode::OK, Some("stopped"), Some("owner")), "{stopped}");
    assert_eq!(w.machine(&machine).await.unwrap()["sandbox"]["stopped_reason"], "owner");

    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let (s, r) = w.req("POST", &path, Some(message("w1"))).await;
    assert_eq!((s, r["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("machine_offline")), "{r}");
    assert!(r["error"].as_str().unwrap().contains("still waking"), "{r}");
    assert_eq!(w.sandbox(&id).await.unwrap()["desired"], "running", "an owner's stop is undone by a message");
    w.instance_is(&id, "running").await;
    // Up now: the same id goes through, once.
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    let w = Arc::new(w);
    let send = {
        let (w, path) = (w.clone(), path.clone());
        tokio::spawn(async move { w.req("POST", &path, Some(message("w1"))).await })
    };
    match d.recv().await {
        Some(RelayFrame::Command { id, .. }) => assert_eq!(id, "w1"),
        other => panic!("expected the command, got {other:?}"),
    }
    d.send(&DaemonFrame::Reply { id: "w1".into(), result: Reply::Ok }).await;
    assert_eq!(send.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
    drop(d);
    w.wait_online(&machine, false).await;

    // Being deleted (the service is slow to): never woken.
    w.mock.lock().fail_deletes = true;
    let (s, _) = w.req("DELETE", &format!("/v1/code/agents/acme/sandboxes/{id}"), None).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let starts = w.mock.lock().calls.iter().filter(|(c, _)| c.ends_with("/start")).count();
    let (s, r) = w.req("POST", &path, Some(message("w2"))).await;
    assert_eq!((s, r["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("machine_offline")), "{r}");
    assert!(r["error"].as_str().unwrap().contains("being deleted"), "{r}");
    assert_eq!(w.mock.lock().calls.iter().filter(|(c, _)| c.ends_with("/start")).count(), starts);
    // Deleted: its machine is gone.
    w.mock.lock().fail_deletes = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.sandbox(&id).await.is_some() {
        assert!(Instant::now() < deadline, "never deleted");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(w.req("POST", &path, Some(message("w3"))).await.0, StatusCode::NOT_FOUND);
}

/// An org's pool on one of its sandboxes (docs/code/bots.md §6.3): refused while the sandbox's
/// daemon doesn't say it can run the proxy (an image without it), whatever roll expects of the
/// image; taken once it does, `pool.setup` going to that sandbox, and shown as a sandbox host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_hosts_the_pool_only_when_its_daemon_can_run_the_proxy() {
    let w = Arc::new(world(|_| {}).await);
    let (id, machine, token) = w.running().await;
    let pool = "/v1/code/agents/acme/bots/pool";
    let on = json!({ "host": { "kind": "sandbox", "id": id } });
    let (s, v) = w.req("POST", pool, Some(on.clone())).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("pool_sandbox")), "not connected yet: {v}");
    let (d, _) = Daemon::connect(&w.url, &token).await;
    let (s, v) = w.req("POST", pool, Some(on.clone())).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("pool_sandbox")), "an image without the proxy: {v}");
    assert!(v["error"].as_str().unwrap().contains("without the pool's proxy"), "{v}");
    assert_eq!(w.req("POST", pool, Some(json!({ "host": { "kind": "sandbox", "id": "sbx_nope" } }))).await.1["code"], "not_your_sandbox");
    drop(d);
    w.wait_online(&machine, false).await;

    let (mut d, _) = Daemon::connect_with(&w.url, &token, agent_proto::MachineInfo { pool: Some("v8.1.4".into()), ..common::daemon::info() }).await;
    let made = {
        let w = w.clone();
        tokio::spawn(async move { w.req("POST", pool, Some(json!({ "host": { "kind": "sandbox", "id": id } }))).await })
    };
    let Some(RelayFrame::Command { id: cmd, command, .. }) = d.recv().await else { panic!("no command came") };
    assert!(matches!(*command, agent_proto::Command::PoolSetup { .. }), "{command:?}");
    let status = agent_proto::PoolStatus { running: true, version: "v8.1.4".into(), url: None, local_url: "http://127.0.0.1:8317".into(), accounts: vec![], clients: vec![], error: None };
    d.send(&DaemonFrame::Reply { id: cmd, result: Reply::PoolStatus(status) }).await;
    let (s, p) = made.await.unwrap();
    assert_eq!(s, StatusCode::CREATED, "{p}");
    assert_eq!((p["state"].as_str(), p["host"]["kind"].as_str(), p["host"]["id"].as_str(), p["proxy_version"].as_str()), (Some("ready"), Some("sandbox"), Some(machine.as_str()), Some("v8.1.4")), "{p}");
}

// ── docker ──

fn docker_available() -> bool {
    std::process::Command::new("docker").args(["info", "--format", "{{.ServerVersion}}"]).output().is_ok_and(|o| o.status.success())
}

fn inspect(name: &str, format: &str) -> String {
    let out = std::process::Command::new("docker").args(["inspect", "-f", format, name]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The docker backend makes hardened containers: no new privileges, no capabilities, limits,
/// its own home volume, no host network or Docker socket, the env through a file that's gone
/// after; stop, start and delete (with the volume).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_docker_backend_runs_hardened_containers() {
    if !docker_available() {
        eprintln!("skipped: no Docker");
        return;
    }
    let net = format!("roll-sandboxes-test{}", std::process::id());
    let config = DockerConfig {
        image: "busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec".into(),
        runtime: Runtime::Auto,
        command: vec!["sleep".into(), "3600".into()],
        dedicated_network: net.clone(),
        ..Default::default()
    };
    let d = Docker::new(config.clone(), None);
    let id = format!("sbx_test{}", std::process::id());
    let spec = SandboxSpec {
        id: id.clone(),
        name: "box".into(),
        size: default_sizes()[0].clone(),
        env: [("ROLL_AGENT_TOKEN".to_string(), "rlm_docker_test".to_string()), ("ANTHROPIC_API_KEY".to_string(), "sk-ant-x".to_string())].into(),
        account: String::new(),
        copy_of: None,
        unset: Vec::new(),
    };
    let name = d.create(&spec).await.unwrap();
    assert_eq!(name, format!("roll-sbx-test{}", std::process::id()));
    // Idempotent: a second create finds it.
    assert_eq!(d.create(&spec).await.unwrap(), name);
    assert_eq!(d.find(&id).await.unwrap().as_deref(), Some(name.as_str()));
    let deadline = Instant::now() + Duration::from_secs(30);
    while d.status(&name).await.unwrap() != BackendState::Running {
        assert!(Instant::now() < deadline, "never running");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(inspect(&name, "{{json .HostConfig.CapDrop}}"), r#"["ALL"]"#);
    assert_eq!(inspect(&name, "{{json .HostConfig.SecurityOpt}}"), r#"["no-new-privileges"]"#);
    assert_eq!(inspect(&name, "{{.HostConfig.Privileged}}"), "false");
    assert_eq!(inspect(&name, "{{.HostConfig.PidsLimit}}"), "1024");
    assert_eq!(inspect(&name, "{{.HostConfig.Memory}} {{.HostConfig.MemorySwap}} {{.HostConfig.NanoCpus}}"), format!("{0} {0} 2000000000", 4u64 << 30));
    // Its own network, made on first use, where sandboxes can't reach each other.
    assert_eq!(inspect(&name, "{{.HostConfig.NetworkMode}}"), net);
    let icc = std::process::Command::new("docker").args(["network", "inspect", "-f", "{{index .Options \"com.docker.network.bridge.enable_icc\"}}", &net]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&icc.stdout).trim(), "false");
    let tagged = d.tagged().await.unwrap();
    assert!(tagged.iter().any(|t| t.backend_id == name && t.sandbox_id == id), "{tagged:?}");
    assert_eq!(inspect(&name, "{{.HostConfig.Init}}"), "true");
    let mounts = inspect(&name, "{{range .Mounts}}{{.Type}}:{{.Name}}:{{.Destination}} {{end}}");
    assert_eq!(mounts, format!("volume:{name}-home:/home/roll"));
    assert!(!inspect(&name, "{{json .Mounts}}").contains("docker.sock"));
    let env = inspect(&name, "{{json .Config.Env}}");
    assert!(env.contains("ROLL_AGENT_TOKEN=rlm_docker_test") && env.contains("ANTHROPIC_API_KEY=sk-ant-x"), "{env}");
    // The env file is gone.
    let leftovers: Vec<_> = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("roll-sandbox-")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // Recreate on another reference to this same local image. Keep the actual file,
    // env and hardening, and never start a replacement for a stopped container.
    let exec = |cmd: &str| {
        let out = std::process::Command::new("docker").args(["exec", &name, "sh", "-c", cmd]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    exec("echo kept > /home/roll/marker");
    let updated = Docker::new(DockerConfig { image: inspect(&name, "{{.Image}}"), ..config }, None);
    let old = inspect(&name, "{{.Id}}");
    updated.update_image(&name, &spec, true).await.unwrap();
    assert_ne!(inspect(&name, "{{.Id}}"), old);
    assert_eq!(updated.inspect(&name).await.unwrap(), Seen { state: BackendState::Running, image: Some(BackendImage { name: updated.image().unwrap(), pending: false }), disk: None });
    assert_eq!(exec("cat /home/roll/marker"), b"kept\n");
    let env = inspect(&name, "{{json .Config.Env}}");
    assert!(env.contains("ROLL_AGENT_TOKEN=rlm_docker_test") && env.contains("ANTHROPIC_API_KEY=sk-ant-x"));
    assert_eq!(inspect(&name, "{{json .HostConfig.CapDrop}}"), r#"["ALL"]"#);
    d.stop(&name).await.unwrap();
    d.update_image(&name, &spec, false).await.unwrap();
    assert_eq!(d.status(&name).await.unwrap(), BackendState::Stopped);
    d.start(&name).await.unwrap();
    assert_eq!(d.status(&name).await.unwrap(), BackendState::Running);
    assert_eq!(exec("cat /home/roll/marker"), b"kept\n");
    d.delete(&name).await.unwrap();
    assert_eq!(d.status(&name).await.unwrap(), BackendState::Gone);
    assert_eq!(d.find(&id).await.unwrap(), None);
    let vol = std::process::Command::new("docker").args(["volume", "inspect", &format!("{name}-home")]).output().unwrap();
    assert!(!vol.status.success(), "the home volume is removed too");
    // Deleting again is fine.
    d.delete(&name).await.unwrap();
    let _ = std::process::Command::new("docker").args(["network", "rm", &net]).output();
}

/// The real sandbox image (`deploy/agent/Dockerfile`), started with the env a sandbox gets and the
/// docker backend's hardening: `roll agent up` takes the machine token from its environment and
/// comes online as that machine, with both providers installed. Opt-in (the image takes a while to
/// build): `docker build -f deploy/agent/Dockerfile -t roll-agent-sandbox:dev .` and set
/// `ROLL_SANDBOX_TEST_IMAGE=roll-agent-sandbox:dev`. The container uses the host's network here
/// only so it reaches this test's server on any host's firewall; the backend never does that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sandbox_image_comes_online_with_its_token() {
    let Some(image) = std::env::var("ROLL_SANDBOX_TEST_IMAGE").ok().filter(|i| !i.is_empty()) else {
        eprintln!("skipped: set ROLL_SANDBOX_TEST_IMAGE to the sandbox image");
        return;
    };
    assert!(docker_available(), "ROLL_SANDBOX_TEST_IMAGE needs Docker");
    let a = app_with(|c| c.admin_token = Some(ADMIN.into()));
    let url = a.serve().await;
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), Some(ADMIN)).await;
    let (s, minted) = a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "image" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{minted}");
    let (machine, token) = (minted["machine"]["id"].as_str().unwrap().to_string(), minted["token"].as_str().unwrap().to_string());
    let name = format!("roll-sbx-imagetest{}", std::process::id());
    let env = [("ROLL_API_URL", url.as_str()), ("ROLL_AGENT_TOKEN", &token), ("ROLL_AGENT_MACHINE", &machine), ("ROLL_AGENT_OWNER", "acme"), ("ROLL_AGENT_NAME", "image")];
    let mut cmd = std::process::Command::new("docker");
    cmd.args(["run", "-d", "--name", &name, "--network", "host", "--init", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--pids-limit", "1024"]);
    // What the daemon keeps to run agents as their own user (docs/code/agents.md, "Two users").
    cmd.args(["--cap-add", "SETUID", "--cap-add", "SETGID", "--cap-add", "KILL"]);
    for (k, v) in env {
        cmd.env(k, v).args(["-e", k]);
    }
    let out = cmd.arg(&image).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let deadline = Instant::now() + Duration::from_secs(60);
    let online = loop {
        let (_, ms) = a.req("GET", "/v1/code/agents/acme/machines", None, Some(ADMIN)).await;
        let m = ms.as_array().unwrap().iter().find(|m| m["id"] == machine.as_str()).cloned().unwrap();
        if m["online"] == true {
            break m;
        }
        if Instant::now() > deadline {
            let logs = std::process::Command::new("docker").args(["logs", "--tail", "50", &name]).output().unwrap();
            let _ = std::process::Command::new("docker").args(["rm", "-fv", &name]).output();
            panic!("never online: {m}\n{}{}", String::from_utf8_lossy(&logs.stdout), String::from_utf8_lossy(&logs.stderr));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let _ = std::process::Command::new("docker").args(["rm", "-fv", &name]).output();
    assert_eq!((online["info"]["home"].as_str(), online["info"]["hostname"].is_string()), (Some("/home/roll/agent"), true), "the agent user's home: {online}");
    assert!(online["info"]["pool"].as_str().is_some_and(|v| v.starts_with('v')), "it carries the pool's proxy: {online}");
    let providers = online["info"]["providers"].as_array().unwrap();
    for p in ["codex", "claude"] {
        let info = providers.iter().find(|x| x["id"] == p).unwrap_or_else(|| panic!("{p}: {online}"));
        assert_eq!(info["installed"], true, "{info}");
    }
}

/// A control.db from before prices followed the provider opens with what was charged kept: a
/// month's running time at roll's old price (from before that, a price a month: 2000¢ is 3¢ a
/// running hour) becomes the amount charged, its provider's cost unknown, and the sandbox takes
/// the new rates at its next look (every sandbox query answered 500 on a database the schema had
/// moved past).
#[test]
fn a_database_with_roll_prices_opens_with_what_was_charged() {
    use code_control::agents::sandbox::store;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.db");
    {
        let sql = code_sql::Db::open_sqlite(&path, code_sql::SqliteOptions::default()).unwrap();
        sql.ensure_schema(
            "CREATE TABLE agent_sandboxes (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, machine_id TEXT NOT NULL, name TEXT NOT NULL, backend TEXT NOT NULL, \
             backend_id TEXT, size TEXT NOT NULL, cpu INTEGER NOT NULL, memory_gb INTEGER NOT NULL, disk_gb INTEGER NOT NULL, monthly_cents INTEGER NOT NULL, \
             status TEXT NOT NULL, desired TEXT NOT NULL, sealed TEXT, error TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, metered_at INTEGER, \
             deleted_at INTEGER); \
             CREATE TABLE agent_sandbox_usage (sandbox_id TEXT NOT NULL, month TEXT NOT NULL, owner_id TEXT NOT NULL, size TEXT NOT NULL, \
             monthly_cents INTEGER NOT NULL, running_ms INTEGER NOT NULL, PRIMARY KEY (sandbox_id, month));",
        )
        .unwrap();
        sql.execute(
            "INSERT INTO agent_sandboxes (id, owner_id, machine_id, name, backend, size, cpu, memory_gb, disk_gb, monthly_cents, status, desired, created_at, updated_at) \
             VALUES ('sbx_old', 'own_1', 'mch_1', 'box', 'docker', 'standard', 2, 4, 20, 2000, 'running', 'running', 1, 1)",
            (),
        )
        .unwrap();
        sql.execute(
            "INSERT INTO agent_sandbox_usage (sandbox_id, month, owner_id, size, monthly_cents, running_ms) \
             VALUES ('sbx_old', '2026-11', 'own_1', 'standard', 2000, 3600000)",
            (),
        )
        .unwrap();
    }
    // Twice: the second open must leave the converted amounts alone.
    for _ in 0..2 {
        let sql = code_sql::Db::open_sqlite(&path, code_sql::SqliteOptions::default()).unwrap();
        let db = code_control::db::Db::open(sql).unwrap();
        let live = store::live(db.sql(), "own_1").unwrap();
        assert_eq!((live.len(), live[0].rates), (1, None));
        let u = &store::usage(db.sql(), "own_1", "2026-11").unwrap()[0];
        assert_eq!((u.running_ms, u.price_nanos, u.cost_nanos), (3_600_000, 30_000_000, None), "an hour at 3¢");
        assert!(!db.sql().has_column("agent_sandbox_usage", "hourly_cents").unwrap());
    }
}

/// Each look's time is charged at the rate of the look before: what the provider charges, plus
/// roll's markup, exactly (fractions of a cent included), running or asleep. A rate that changes
/// mid-month (the operator's, or the provider's) counts from the look that first sees it; the
/// hours before keep theirs.
#[test]
fn each_look_is_charged_at_its_rate_plus_the_markup() {
    use code_control::agents::sandbox::store::{self, NewSandbox, Observed};
    use code_control::agents::sandbox::SandboxRates;
    use code_control::pricing::Markup;
    use agent_proto::SandboxStatus;
    let dir = tempfile::tempdir().unwrap();
    let db = code_control::db::Db::open(code_sql::Db::open_sqlite(&dir.path().join("control.db"), code_sql::SqliteOptions::default()).unwrap()).unwrap();
    let rates = |running, stopped| SandboxRates { cost: HourlyCost { running, stopped }, markup: Markup(20) };
    // 0.36¢ an hour, then 1.8¢ (0.1¢ asleep).
    let (before, after) = (rates(3_600_000, 0), rates(18_000_000, 1_000_000));
    let size = Size::new("standard", 2, 4, 8);
    let new = NewSandbox { id: "sbx_1", owner_id: "own_1", machine_id: "mch_1", name: "box", backend: "docker", size: &size, rates: before, token_hash: "h", sealed: "s", max: 5, secrets_by: None, secrets_from: None, project: None, copy_of: None, nonce: None, idle_minutes: None };
    assert!(matches!(store::create(db.sql(), &new).unwrap(), store::Created::Ok(..)));
    db.sql().execute("UPDATE agent_machines SET last_seen = 1 WHERE id = 'mch_1'", ()).unwrap();
    let hour = 3_600_000;
    let t0 = chrono::DateTime::parse_from_rfc3339("2026-11-10T00:00:00Z").unwrap().timestamp_millis();
    let look = |status, rates, at| {
        let o = Observed { status, image: None, image_target: None, error: None, plan_limit: None, backend_id: None, disk_gb: 8, disk_max_gb: None, unseal: false };
        store::observe(db.sql(), "sbx_1", &o, rates, t0 + at).unwrap().unwrap()
    };
    look(SandboxStatus::Running, before, 0);
    // An hour at the old rate; the rate changes here.
    let (s, _) = look(SandboxStatus::Running, after, hour);
    assert_eq!(s.info().hourly.unwrap().running.price_usd, 0.0216, "the canvas shows the new rate");
    // Two hours at the new one, then an hour asleep.
    look(SandboxStatus::Stopped, after, 3 * hour);
    look(SandboxStatus::Stopped, after, 4 * hour);
    let u = &store::usage(db.sql(), "own_1", "2026-11").unwrap()[0];
    assert_eq!((u.running_ms, u.stopped_ms), (3 * hour, hour));
    let cost = 3_600_000 + 2 * 18_000_000 + 1_000_000;
    assert_eq!((u.cost_nanos, u.price_nanos), (Some(cost), cost * 6 / 5));
}

/// Values copied from roll secrets go to a sandbox's code only while their copier may reveal
/// them: once they're taken off the project, the next start is without them, says so, and keeps
/// the rest of what the sandbox was made with. Once their account is disabled, a running sandbox
/// stops at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_copiers_sandbox_starts_without_the_values() {
    let instances = Arc::new(Instances::default());
    let backend = instances.clone();
    let w = world(move |c| c.backend = Some(BackendConfig::External(ExternalBackend(backend)))).await;
    let secrets = Arc::new(Reveals::default());
    w.a.code.set_secret_env(secrets.clone());
    let id = w.create_as("usr_ada", json!({ "name": "box", "env": { "ANTHROPIC_API_KEY": "sk-ant-owner-key" }, "secrets": { "project": "acme", "environment": "development" } })).await;
    w.until(&id, "running", status_is("running")).await;
    let env = |k: &str| instances.0.lock()[&id].1.get(k).cloned();
    assert_eq!(env("DATABASE_URL").as_deref(), Some("postgres://dev-only"));
    // Read again at each start: while ada still may, a stop and a start keep them.
    w.restart(&id).await;
    assert_eq!(env("DATABASE_URL").as_deref(), Some("postgres://dev-only"));
    let start = format!("/v1/code/agents/acme/sandboxes/{id}/start");

    // Ada's account is disabled: rolld's offboarding hook stops the sandbox at once (only the
    // running ones she copied into, once), and the owner's next start is without what she copied.
    secrets.removed.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(w.a.code.stop_sandboxes_copied_by(|by| Ok(by == "usr_bob")).await.unwrap(), 0);
    assert_eq!(w.a.code.stop_sandboxes_copied_by(|by| Ok(by == "usr_ada")).await.unwrap(), 1);
    w.until(&id, "stopped", status_is("stopped")).await;
    assert_eq!(w.a.code.stop_sandboxes_copied_by(|by| Ok(by == "usr_ada")).await.unwrap(), 0, "already stopping");
    let (s, v) = w.req("POST", &start, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let s = w.until(&id, "running without them", |s| s["status"] == "running" && s["secrets_dropped"].is_string()).await;
    assert!(s["secrets_dropped"].as_str().unwrap().contains("usr_ada may no longer reveal development"), "{s}");
    assert!(!s.to_string().contains("postgres://dev-only"), "{s}");
    assert_eq!(env("DATABASE_URL"), None);
    assert_eq!(env("ANTHROPIC_API_KEY").as_deref(), Some("sk-ant-owner-key"), "the owner's own env stays");
    assert!(env("ROLL_AGENT_TOKEN").is_some_and(|t| t.starts_with("rlm_")), "it keeps its machine token");
}

/// A key of the copied folder that doesn't resolve for the copier (a reference to production,
/// which is protected) stops nothing it didn't copy: the sandbox starts with what it copied and
/// doesn't name the other key. Once a key it copied doesn't resolve, it starts without that one
/// and says which and why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_leaves_out_only_the_copied_keys_that_dont_resolve() {
    let instances = Arc::new(Instances::default());
    let backend = instances.clone();
    let w = world(move |c| c.backend = Some(BackendConfig::External(ExternalBackend(backend)))).await;
    let secrets = Arc::new(Reveals::default());
    w.a.code.set_secret_env(secrets.clone());
    let protected = |k: &str| (k.to_string(), "references production, which is protected".to_string());
    secrets.unresolved.lock().push(protected("STRIPE_KEY"));
    let id = w.create_as("usr_ada", json!({ "name": "box", "secrets": { "project": "acme", "environment": "development" } })).await;
    let s = w.until(&id, "running", status_is("running")).await;
    let env = |k: &str| instances.0.lock()[&id].1.get(k).cloned();
    assert_eq!(env("DATABASE_URL").as_deref(), Some("postgres://dev-only"));
    assert!(s["secrets_unset"].is_null() && !s.to_string().contains("STRIPE_KEY"), "{s}");

    secrets.unresolved.lock().push(protected("DATABASE_URL"));
    let s = w.restart(&id).await;
    assert_eq!(env("DATABASE_URL"), None);
    let unset = s["secrets_unset"].as_str().unwrap_or_default();
    assert!(unset.contains("DATABASE_URL (references production, which is protected)") && !unset.contains("STRIPE_KEY"), "{s}");
    assert!(s["secrets_dropped"].is_null(), "{s}");
}

// ── roll's machines ──

const MK: &str = "mk_test_key_never_shown";
const OLD: &str = "ghcr.io/roll-sh/agent@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const IMAGE: &str = "ghcr.io/roll-sh/agent@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// A mock of the machines service: what it holds, and what it was asked.
#[derive(Default)]
struct Fleet {
    machines: BTreeMap<String, Value>,
    warm: Vec<String>,
    warm_puts: Vec<Value>,
    fail_warm: bool,
    /// Each machine's env (write-only: never in an answer), as created and changed.
    envs: BTreeMap<String, BTreeMap<String, Value>>,
    /// Create bodies received, in order.
    creates: Vec<Value>,
    /// `METHOD /path` of every call, with an action's body.
    calls: Vec<(String, Value)>,
    next: u32,
    /// What the next creates answer instead of making a machine: a status, its `error` and its
    /// `Retry-After`.
    on_create: Vec<(StatusCode, Value, Option<u64>)>,
    /// The next creates make the machine, then answer 500 as if the answer was lost.
    lose_answers: usize,
    /// New machines stay `creating` until the test says they run.
    hold_creating: bool,
    /// Deletes answer 500 (a sandbox stays `deleting`).
    fail_deletes: bool,
    /// No host has room: a start leaves the machine as it was, wanted running, saying
    /// `no_capacity`, and nothing tries it again but another start.
    full: bool,
    /// A machine that just came to rest is still being written to object storage.
    saving: bool,
    /// A service from before `own_users`: it ignores the field.
    one_user: bool,
}

type F = Arc<Mutex<Fleet>>;

impl Fleet {
    /// The machine tagged with roll's sandbox: its id and record.
    fn of(&self, sandbox: &str) -> (String, Value) {
        self.machines.iter().find(|(_, m)| m["metadata"]["roll_sandbox"] == sandbox).map(|(k, m)| (k.clone(), m.clone())).expect("a machine")
    }

    /// The bodies of each `action` asked of machine `id`.
    fn asked(&self, id: &str, action: &str) -> Vec<Value> {
        let call = format!("POST /v1/machines/{id}/{action}");
        self.calls.iter().filter(|(c, _)| *c == call).map(|(_, b)| b.clone()).collect()
    }
}

fn machines_authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {MK}"))
}

async fn m_create(State(f): State<F>, h: HeaderMap, Json(body): Json<Value>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    f.calls.push(("POST /v1/machines".into(), Value::Null));
    f.creates.push(body.clone());
    if !f.on_create.is_empty() {
        let (status, error, retry_after) = f.on_create.remove(0);
        let mut r = (status, Json(json!({ "error": error }))).into_response();
        if let Some(s) = retry_after {
            r.headers_mut().insert("retry-after", s.to_string().parse().unwrap());
        }
        return r;
    }
    f.next += 1;
    let id = format!("m_{:026}", f.next);
    let state = if f.hold_creating { "creating" } else { "running" };
    let mut m = json!({
        "id": id, "state": state, "desired": "running", "tier": body["tier"], "image": body["image"], "size": body["size"],
        "home": body["home"], "metadata": body["metadata"], "network": body["network"], "account": body["account"], "host_id": "h_1",
        "disk_max_gb": 64, "last_wake": null, "disk_used_bytes": 0, "error": null, "usage": null, "created_at": 1, "updated_at": 1,
    });
    if !f.one_user && body["own_users"].is_u64() {
        m["own_users"] = body["own_users"].clone();
    }
    let env = body["env"].as_object().map(|e| e.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    f.envs.insert(id.clone(), env);
    f.machines.insert(id, m.clone());
    if f.lose_answers > 0 {
        f.lose_answers -= 1;
        return err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error");
    }
    (StatusCode::CREATED, Json(m)).into_response()
}

/// `GET /v1/machines?metadata.roll_sandbox=…`: every filter must match.
async fn m_list(State(f): State<F>, h: HeaderMap, axum::extract::Query(q): axum::extract::Query<BTreeMap<String, String>>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    f.calls.push(("GET /v1/machines".into(), json!(q)));
    let all: Vec<Value> = f.machines.values().filter(|m| q.get("metadata.roll_sandbox").is_none_or(|s| m["metadata"]["roll_sandbox"] == s.as_str())).cloned().collect();
    Json(json!({ "machines": all })).into_response()
}

async fn m_one(State(f): State<F>, h: HeaderMap, Path(id): Path<String>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    f.calls.push((format!("GET /v1/machines/{id}"), Value::Null));
    match f.machines.get(&id) {
        Some(m) => Json(m.clone()).into_response(),
        None => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

async fn m_delete(State(f): State<F>, h: HeaderMap, Path(id): Path<String>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    f.calls.push((format!("DELETE /v1/machines/{id}"), Value::Null));
    if f.fail_deletes {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "internal_error");
    }
    match f.machines.remove(&id) {
        Some(mut m) => {
            (m["state"], m["desired"]) = (json!("deleting"), json!("deleted"));
            (StatusCode::ACCEPTED, Json(m)).into_response()
        }
        None => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// `start` (its `env_change` merged into the stored env; a sleeping machine wakes), `stop` and
/// `sleep`; one that doesn't apply is 409 `invalid_state`.
async fn m_action(State(f): State<F>, h: HeaderMap, Path((id, action)): Path<(String, String)>, Json(body): Json<Value>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    f.calls.push((format!("POST /v1/machines/{id}/{action}"), body.clone()));
    let Some(state) = f.machines.get(&id).map(|m| m["state"].as_str().unwrap_or("").to_string()) else { return err(StatusCode::NOT_FOUND, "not_found") };
    if action == "copy" {
        // At rest it's copied once its last writes are kept.
        if f.saving {
            return err(StatusCode::CONFLICT, "conflict");
        }
        f.next += 1;
        let copy = format!("m_{:026}", f.next);
        let mut m = f.machines[&id].clone();
        (m["id"], m["metadata"], m["image"]) = (json!(copy), body["metadata"].clone(), body["image"].clone());
        (m["state"], m["desired"]) = (json!("running"), json!("running"));
        let mut env = f.envs[&id].clone();
        for k in body["env_change"]["unset"].as_array().unwrap() {
            env.remove(k.as_str().unwrap());
        }
        env.extend(body["env_change"]["set"].as_object().unwrap().clone());
        f.envs.insert(copy.clone(), env);
        f.machines.insert(copy, m.clone());
        return (StatusCode::CREATED, Json(m)).into_response();
    }
    if action == "resize" {
        let m = f.machines.get_mut(&id).unwrap();
        for (k, at) in [("disk_gb", "/size/disk_gb"), ("disk_max_gb", "/disk_max_gb")] {
            if body[k].is_u64() {
                *m.pointer_mut(at).unwrap() = body[k].clone();
            }
        }
        return (StatusCode::ACCEPTED, Json(m.clone())).into_response();
    }
    if action == "image" {
        let m = f.machines.get_mut(&id).unwrap();
        if m["image"] == body["image"] {
            return Json(m.clone()).into_response();
        }
        m["image"] = body["image"].clone();
        m["image_pending"] = json!(true);
        return (StatusCode::ACCEPTED, Json(m.clone())).into_response();
    }
    let next = match (action.as_str(), state.as_str()) {
        ("start", "stopped" | "sleeping" | "released") => "running",
        ("stop", "running" | "sleeping" | "stopped") => "stopped",
        ("sleep", "running") => "sleeping",
        ("start" | "stop" | "sleep", _) => return err(StatusCode::CONFLICT, "invalid_state"),
        _ => return err(StatusCode::NOT_FOUND, "not_found"),
    };
    if let Some(change) = body.get("env_change") {
        let env = f.envs.get_mut(&id).unwrap();
        for k in change["unset"].as_array().into_iter().flatten() {
            env.remove(k.as_str().unwrap());
        }
        for (k, v) in change["set"].as_object().into_iter().flatten() {
            env.insert(k.clone(), v.clone());
        }
    }
    let full = f.full;
    let m = f.machines.get_mut(&id).unwrap();
    if action == "start" && full {
        (m["desired"], m["error"]) = (json!("running"), json!({ "code": "no_capacity", "message": "no host has room to wake this machine" }));
        return (StatusCode::ACCEPTED, Json(m.clone())).into_response();
    }
    if action == "start" {
        m["error"] = Value::Null;
        m.as_object_mut().unwrap().remove("image_pending");
        m.as_object_mut().unwrap().remove("released");
    }
    (m["state"], m["desired"]) = (json!(next), json!(next));
    (StatusCode::ACCEPTED, Json(m.clone())).into_response()
}

/// `PUT /v1/machines/{id}/account {account}`: the machine moves to another billing account.
async fn m_move(State(f): State<F>, h: HeaderMap, Path((id, what)): Path<(String, String)>, Json(body): Json<Value>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    f.calls.push((format!("PUT /v1/machines/{id}/{what}"), body.clone()));
    let Some(m) = f.machines.get_mut(&id).filter(|_| what == "account") else { return err(StatusCode::NOT_FOUND, "not_found") };
    m["account"] = body["account"].clone();
    (StatusCode::ACCEPTED, Json(m.clone())).into_response()
}

/// Roll billing's calls about an account: `PUT …/quotas`, `POST …/suspend` and `…/resume`.
async fn m_accounts(State(f): State<F>, h: HeaderMap, method: axum::http::Method, Path((account, what)): Path<(String, String)>, body: axum::body::Bytes) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    f.lock().calls.push((format!("{method} /v1/accounts/{account}/{what}"), body));
    Json(json!({})).into_response()
}

async fn m_warm(State(f): State<F>, h: HeaderMap, body: Option<Json<Value>>) -> Response {
    if !machines_authed(&h) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut f = f.lock();
    if let Some(Json(body)) = body {
        f.warm_puts.push(body.clone());
        if std::mem::take(&mut f.fail_warm) {
            return err(StatusCode::SERVICE_UNAVAILABLE, "try_again");
        }
        f.warm = serde_json::from_value(body["images"].clone()).unwrap();
    }
    Json(json!({ "images": f.warm })).into_response()
}

/// The mock on a free port: its URL and state.
async fn fleet() -> (String, F) {
    let f: F = Arc::default();
    let router = Router::new()
        .route("/v1/features", get(async || Json(json!({ "copies": true }))))
        .route("/v1/images/warm", get(m_warm).put(m_warm))
        .route("/v1/machines", get(m_list).post(m_create))
        .route("/v1/machines/{id}", get(m_one).delete(m_delete))
        .route("/v1/machines/{id}/{action}", post(m_action).put(m_move))
        .route("/v1/accounts/{account}/{what}", axum::routing::put(m_accounts).post(m_accounts))
        .with_state(f.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, f)
}

/// A create machines can't place now (worth trying again).
fn no_capacity() -> (StatusCode, Value, Option<u64>) {
    (StatusCode::SERVICE_UNAVAILABLE, json!({ "code": "no_capacity", "message": "no host has room" }), None)
}

/// A create machines refuses (trying again won't help).
fn refused() -> (StatusCode, Value, Option<u64>) {
    (StatusCode::BAD_REQUEST, json!({ "code": "invalid_spec", "message": "image not allowed for this account" }), None)
}

fn machines_config(url: &str) -> MachinesConfig {
    let mut c = MachinesConfig::new(MK.into(), IMAGE.into()).unwrap();
    c.url = url.into();
    c
}

/// A machines client of its own (what the server's reconciler and sweep use).
fn machines_client(url: &str) -> Machines {
    Machines::new(machines_config(url)).unwrap()
}

/// roll with sandboxes on a mock machines service: the world, the mock's URL and its state.
async fn machines_world(f: impl FnOnce(&mut SandboxConfig)) -> (World, String, F) {
    let w = world(f).await;
    let (url, fleet) = (w.mock_url.clone(), w.mock.clone());
    (w, url, fleet)
}

/// A sandbox made on an image published as two-user starts as root with a home that's `roll`'s, and
/// its env tells its daemon to lay it out so (a bot has full access only there); a service that
/// ignores that is asked once, and later sandboxes are one user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_on_a_two_user_image_gets_its_own_users() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("releases")).unwrap();
    let pin = dir.path().join(code_control::agents::sandbox::machines::PIN_KEY);
    let publish = |pinned: Value| std::fs::write(&pin, pinned.to_string()).unwrap();
    let from = dir.path().to_str().unwrap().to_string();
    let world_on = |from: String| {
        world(move |c| {
            let Some(BackendConfig::Machines(m)) = &mut c.backend else { panic!("machines") };
            m.image_from = Some(from);
        })
    };
    let made = async |w: &World, name: &str| {
        // The server reads the pin as it starts, before it warms the hosts with its image.
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.mock.lock().warm.is_empty() {
            assert!(Instant::now() < deadline, "never read the published image");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let id = w.create(json!({ "name": name })).await["sandbox"]["id"].as_str().unwrap().to_string();
        w.until(&id, "running", status_is("running")).await;
        let f = w.mock.lock();
        let body = f.creates.iter().find(|c| c["metadata"]["roll_sandbox"] == id.as_str()).unwrap();
        (body["own_users"].clone(), body["env"]["ROLL_AGENT_LAYOUT"].clone())
    };
    let (two, one) = ((json!(10_001), json!("two-users")), (Value::Null, Value::Null));

    publish(json!({ "image": IMAGE, "layout": "two-users" }));
    let w = world_on(from.clone()).await;
    assert_eq!(made(&w, "two").await, two);
    assert_eq!(made(&w, "two again").await, two);

    let old = world_on(from.clone()).await;
    old.mock.lock().one_user = true;
    assert_eq!(made(&old, "asked").await, two);
    assert_eq!(made(&old, "not asked again").await, one);

    // An image that doesn't say so runs as it always did.
    publish(json!({ "image": IMAGE }));
    assert_eq!(made(&world_on(from).await, "one").await, one);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_sandbox_updates_on_start_but_a_wake_keeps_memory() {
    let w = world(|_| {}).await;
    let (id, machine, token) = w.running().await;
    // Its daemon said hello once: it has memory to keep.
    let (daemon, _) = Daemon::connect(&w.url, &token).await;
    w.wait_online(&machine, true).await;
    drop(daemon);
    w.wait_online(&machine, false).await;
    let (mid, _) = w.mock.lock().of(&id);
    w.mock.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    let base = format!("/v1/code/agents/acme/sandboxes/{id}");
    for state in ["sleeping", "released", "stopped"] {
        w.req("POST", &format!("{base}/stop"), None).await;
        {
            let mut f = w.mock.lock();
            let m = f.machines.get_mut(&mid).unwrap();
            (m["state"], m["desired"]) = (json!(state), json!("sleeping"));
            if state == "stopped" {
                m["released"] = json!(true);
                m["desired"] = json!("stopped");
            }
        }
        let (status, s) = w.req("POST", &format!("{base}/start"), None).await;
        assert_eq!(status, StatusCode::OK, "{s}");
        assert_eq!(s["update_available"], true);
        assert!(w.mock.lock().asked(&mid, "image").is_empty());
    }
    let s = w.restart(&id).await;
    assert_eq!(s["update_available"], false);
    assert_eq!(s["image_pending"], false);
    assert_eq!(s["image_failed"], false);
    let f = w.mock.lock();
    assert_eq!(f.machines[&mid]["image"], IMAGE);
    assert_eq!(f.asked(&mid, "image"), [json!({"image": IMAGE})]);
    let actions: Vec<_> = f.calls.iter().filter(|(call, _)| call.starts_with(&format!("POST /v1/machines/{mid}/"))).map(|(call, _)| call.rsplit('/').next().unwrap()).collect();
    assert!(actions.ends_with(&["stop", "image", "start"]), "{actions:?}");
}

/// The sandbox its owner's gateway runs on takes a newer image while it sleeps, without being woken;
/// not under a thread waiting on someone, not twice to an image that failed there, and no other
/// sandbox's saved memory is touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_asleep_gateways_sandbox_updates_itself() {
    let w = world(|_| {}).await;
    let (id, machine, token) = w.running().await;
    let (mid, _) = w.mock.lock().of(&id);
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    d.upsert(vec![Stamped { seq: 1, entity: thread_record("thr_1", "waiting") }]).await;
    let db = w.a.code.db.sql();
    let deadline = Instant::now() + Duration::from_secs(10);
    while db.query_row("SELECT COUNT(*) FROM agent_entities WHERE machine_id = ?", [&machine], |r| r.get::<_, i64>(0)).unwrap() == 0 {
        assert!(Instant::now() < deadline, "the thread never reached the mirror");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    w.mock.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    db.execute("UPDATE agent_sandboxes SET desired = 'asleep' WHERE id = ?", [&id]).unwrap();
    w.until(&id, "asleep on the old image", |s| s["stopped_reason"] == "idle" && s["update_available"] == true).await;
    let looks = || tokio::time::sleep(Duration::from_millis(500));
    let asked = || w.mock.lock().asked(&mid, "image").len();

    // The gateway's, with a thread waiting on someone: its memory is kept.
    let plan = json!({ "host": machine, "acknowledged_at": 1_700_000_000_000u64 });
    let (s, v) = w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    looks().await;
    assert_eq!(asked(), 0, "a waiting thread's memory is kept");

    // Nothing open on it, but not the gateway's: an ordinary sandbox keeps its memory.
    db.execute("DELETE FROM agent_gateway_plans", ()).unwrap();
    db.execute("DELETE FROM agent_entities WHERE machine_id = ?", [&machine]).unwrap();
    looks().await;
    assert_eq!(asked(), 0, "only the gateway's sandbox updates itself");

    // The gateway's, with nothing open: updated, still asleep.
    let (s, v) = w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let s = w.until(&id, "updated", |s| s["image_pending"] == true).await;
    assert_eq!((&s["desired"], &s["update_available"]), (&json!("asleep"), &json!(false)), "{s}");
    assert_eq!(w.instance(&id), "sleeping");
    assert!(w.mock.lock().asked(&mid, "start").is_empty(), "not woken for it");

    // The pull failed: it keeps the old image, and only the owner's Update tries that one again.
    {
        let mut f = w.mock.lock();
        let m = f.machines.get_mut(&mid).unwrap();
        m.as_object_mut().unwrap().remove("image_pending");
        m["image"] = json!(OLD);
    }
    w.until(&id, "failed", |s| s["image_failed"] == true).await;
    looks().await;
    assert_eq!(asked(), 1);
}

/// A bot's own sandbox whose daemon is from before `bot.no_memory` takes a newer image while it
/// sleeps, without being woken; not under an open terminal, and not once its daemon names it. A
/// person's Update is in the bot's audit too, which its next turns are told from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bots_older_sandbox_updates_itself_while_asleep() {
    let w = world(|_| {}).await;
    let (id, machine, token) = w.running().await;
    let (mid, _) = w.mock.lock().of(&id);
    let db = w.a.code.db.sql();
    let (s, bot) = w.a.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "rev", "provider": "claude", "home": { "kind": "sandbox" } })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{bot}");
    // As the turn that made it leaves them (`turn::home`).
    let home = json!({ "kind": "sandbox", "machine": machine, "sandbox": id }).to_string();
    db.execute("UPDATE bots SET home = ? WHERE handle = 'rev'", [&home]).unwrap();
    db.execute("INSERT INTO bot_sandboxes (sandbox_id, bot_id, created_at) SELECT ?, id, 1 FROM bots WHERE handle = 'rev'", [&id]).unwrap();
    let looks = || tokio::time::sleep(Duration::from_millis(500));
    let asked = || w.mock.lock().asked(&mid, "image").len();

    // Its daemon names it: the sandbox keeps its memory, however old its image.
    let (named, _) = Daemon::connect(&w.url, &token).await;
    w.mock.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    db.execute("UPDATE agent_sandboxes SET desired = 'asleep' WHERE id = ?", [&id]).unwrap();
    w.until(&id, "asleep on the old image", |s| s["stopped_reason"] == "idle" && s["update_available"] == true).await;
    looks().await;
    assert_eq!(asked(), 0, "nothing it needs");
    drop(named);

    // An older one, with a terminal open.
    let older = agent_proto::MachineInfo { features: vec![agent_proto::feature::AGENT_CEILING.into()], ..common::daemon::info() };
    let terminal = serde_json::from_value(json!({ "kind": "terminal", "id": "term_1", "cwd": "/home/roll", "title": "sh", "status": "running", "cols": 80, "rows": 24, "created_at": 1 })).unwrap();
    db.execute("UPDATE agent_sandboxes SET desired = 'running' WHERE id = ?", [&id]).unwrap();
    w.until(&id, "running", status_is("running")).await;
    let (mut d, _) = Daemon::connect_with(&w.url, &token, older).await;
    d.upsert(vec![Stamped { seq: 1, entity: terminal }]).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while db.query_row("SELECT COUNT(*) FROM agent_entities WHERE machine_id = ?", [&machine], |r| r.get::<_, i64>(0)).unwrap() == 0 {
        assert!(Instant::now() < deadline, "the terminal never reached the mirror");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    db.execute("UPDATE agent_sandboxes SET desired = 'asleep' WHERE id = ?", [&id]).unwrap();
    w.until(&id, "asleep again", |s| s["stopped_reason"] == "idle").await;
    looks().await;
    assert_eq!(asked(), 0, "an open terminal's memory is kept");
    let woken = w.mock.lock().asked(&mid, "start").len();

    // Nothing open: updated once, still asleep, and said in the bot's audit.
    db.execute("DELETE FROM agent_entities WHERE machine_id = ?", [&machine]).unwrap();
    let s = w.until(&id, "updated", |s| s["image_pending"] == true).await;
    assert_eq!((&s["desired"], &s["update_available"]), (&json!("asleep"), &json!(false)), "{s}");
    looks().await;
    assert_eq!((w.instance(&id).as_str(), asked(), w.mock.lock().asked(&mid, "start").len()), ("sleeping", 1, woken), "not woken for it");
    let said = || db.query_row("SELECT COUNT(*) FROM bot_audit WHERE action = 'sandbox.updated'", (), |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(said(), 1);

    // The new image failed there. A person's Update tries it again, and is said once.
    {
        let mut f = w.mock.lock();
        let m = f.machines.get_mut(&mid).unwrap();
        m.as_object_mut().unwrap().remove("image_pending");
        m["image"] = json!(OLD);
    }
    w.until(&id, "failed", |s| s["image_failed"] == true).await;
    for _ in 0..2 {
        let (s, v) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/update"), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    assert_eq!((asked(), said()), (2, 2), "the second press changed nothing");
}

/// An image whose daemon can't start never says hello, and machines shows the machine that exited as
/// released (asleep): its next start takes the current image, or it would boot the broken one for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_that_never_connected_starts_on_the_current_image() {
    let w = world(|_| {}).await;
    let (id, _, _) = w.running().await;
    let (mid, _) = w.mock.lock().of(&id);
    w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/stop"), None).await;
    {
        let mut f = w.mock.lock();
        let m = f.machines.get_mut(&mid).unwrap();
        (m["image"], m["state"], m["desired"], m["released"]) = (json!(OLD), json!("stopped"), json!("stopped"), json!(true));
        m["error"] = json!({ "code": "internal", "message": "the machine's processes exited" });
    }
    let (status, s) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/start"), None).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    let s = w.until(&id, "running", status_is("running")).await;
    assert_eq!(s["update_available"], false);
    assert_eq!(w.mock.lock().machines[&mid]["image"], IMAGE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn updating_a_running_sandbox_keeps_its_machine_and_home() {
    let w = world(|_| {}).await;
    let (id, machine, token) = w.running().await;
    let (mid, original) = w.mock.lock().of(&id);
    w.mock.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    let before = w.until(&id, "update offered", |s| s["update_available"] == true).await;
    assert!(!before.to_string().contains(OLD));
    assert!(w.mock.lock().asked(&mid, "image").is_empty());
    for _ in 0..2 {
        let (status, s) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/update"), None).await;
        assert_eq!(status, StatusCode::OK, "{s}");
        assert_eq!(s["image_pending"], true);
        assert_eq!((&s["machine"], &s["status"], &s["update_available"]), (&json!(machine), &json!("running"), &json!(false)));
    }
    // An older host can keep the request pending through many looks. Only the
    // host's boot clears it. No second update or new machine is needed.
    w.mock.lock().machines.get_mut(&mid).unwrap().as_object_mut().unwrap().remove("image_pending");
    w.until(&id, "booted", |s| s["image_pending"] == false && s["image_failed"] == false).await;
    {
        let f = w.mock.lock();
        assert_eq!(f.creates.len(), 1);
        assert_eq!(f.asked(&mid, "image"), [json!({"image": IMAGE})]);
        assert_eq!(f.machines[&mid], original);
        assert_eq!(f.envs[&mid]["ROLL_AGENT_TOKEN"], token);
    }
    // Consent while asleep discards only memory and doesn't wake the machine.
    w.a.code.db.sql().execute("UPDATE agent_sandboxes SET desired = 'asleep' WHERE id = ?", [&id]).unwrap();
    w.until(&id, "asleep", |s| s["stopped_reason"] == "idle").await;
    w.mock.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    let (status, s) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/update"), None).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["desired"], "asleep");
    assert_eq!(s["image_pending"], true);
    let f = w.mock.lock();
    assert_eq!(f.machines[&mid]["state"], "sleeping");
    assert_eq!(f.machines[&mid]["image"], IMAGE);
    assert!(f.asked(&mid, "start").is_empty());
}

/// The service grows a disk that runs low by itself; its owner sets how far, or makes it larger
/// now, within what its memory allows. What an hour costs follows its size.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandboxs_disk_grows_by_itself_and_by_its_owner() {
    let w = world(|_| {}).await;
    let (id, machine, _) = w.running().await;
    let (mid, _) = w.mock.lock().of(&id);
    let s = w.until(&id, "its disk known", |s| s["disk_max_gb"] == 64).await;
    assert_eq!((&s["size"]["disk_gb"], &s["disk_limit_gb"]), (&json!(8), &json!(64)));
    let hourly = s["hourly"]["stopped"]["price_usd"].as_f64().unwrap();

    w.mock.lock().machines.get_mut(&mid).unwrap()["size"]["disk_gb"] = json!(16);
    let s = w.until(&id, "grown by itself", |s| s["size"]["disk_gb"] == 16).await;
    assert!((s["hourly"]["stopped"]["price_usd"].as_f64().unwrap() - 2.0 * hourly).abs() < 1e-9, "{s}");
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None).await;
    let on_canvas = state["machines"].as_array().unwrap().iter().find(|m| m["id"] == machine.as_str()).unwrap();
    assert_eq!(on_canvas["sandbox"]["disk"], json!({ "gb": 16, "max_gb": 64 }), "{on_canvas}");

    let path = format!("/v1/code/agents/acme/sandboxes/{id}/disk");
    let (status, s) = w.req("POST", &path, Some(json!({ "gb": 40, "max_gb": 48 }))).await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!((&s["size"]["disk_gb"], &s["disk_max_gb"]), (&json!(40), &json!(48)));
    assert_eq!(w.mock.lock().asked(&mid, "resize"), [json!({ "disk_gb": 40, "disk_max_gb": 48 })]);
    // Never smaller, nor past what a sandbox with its memory may have; neither is asked for.
    for (body, why) in [(json!({ "gb": 32 }), "only gets larger"), (json!({ "max_gb": 65 }), "up to 64 GB"), (json!({ "gb": 0 }), "up to 64 GB")] {
        let (status, e) = w.req("POST", &path, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
        assert!(e.to_string().contains(why), "{e}");
    }
    assert_eq!(w.mock.lock().asked(&mid, "resize").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_image_pull_keeps_the_old_sandbox_and_offers_retry() {
    let w = world(|_| {}).await;
    let (id, _, _) = w.running().await;
    let (mid, _) = w.mock.lock().of(&id);
    let path = format!("/v1/code/agents/acme/sandboxes/{id}/update");
    w.mock.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    let (_, pending) = w.req("POST", &path, None).await;
    assert_eq!(pending["image_pending"], true);
    // image_failed: the fleet drops the target and boots the previous image.
    {
        let mut f = w.mock.lock();
        let m = f.machines.get_mut(&mid).unwrap();
        m.as_object_mut().unwrap().remove("image_pending");
        m["image"] = json!(OLD);
    }
    let s = w.until(&id, "failure", |s| s["image_failed"] == true).await;
    assert_eq!(s["image_pending"], false);
    assert_eq!(s["update_available"], true);
    assert_eq!(s["status"], "running");
    let (_, retry) = w.req("POST", &path, None).await;
    assert_eq!(retry["image_pending"], true);
    assert_eq!(retry["image_failed"], false);
    assert_eq!(w.mock.lock().asked(&mid, "image").len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_warms_the_current_and_previous_sandbox_images() {
    let (url, fleet) = fleet().await;
    {
        let mut f = fleet.lock();
        f.machines.insert("m_old".into(), json!({"id":"m_old", "metadata":{"roll_sandbox":"sbx_old"}, "image":OLD, "state":"sleeping"}));
        f.warm.push(OLD.into());
        f.fail_warm = true;
    }
    let a = app_with(|c| c.sandboxes.backend = Some(BackendConfig::Machines(machines_config(&url))));
    a.code.start_sandboxes();
    a.code.start_sandboxes();
    let deadline = Instant::now() + Duration::from_secs(10);
    while fleet.lock().warm != [IMAGE, OLD] {
        assert!(Instant::now() < deadline, "the image was never warmed");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let want = json!({"images":[IMAGE, OLD]});
    assert_eq!(fleet.lock().warm_puts, [want.clone(), want]);
    fleet.lock().machines.clear();
    machines_client(&url).warm_images().await.unwrap();
    assert_eq!(fleet.lock().warm, [IMAGE]);
}

/// A sandbox on roll's machines: created from the pinned image with its home, tier and roll's id,
/// put to sleep once idle (a memory checkpoint, not a stop), and woken by a command with a plain
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_on_roll_machines_sleeps_and_a_command_wakes_it() {
    let (w, _, fleet) = machines_world(|c| c.idle_stop = IDLE).await;
    let (_, list) = w.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
    assert_eq!(list["enabled"], true);
    let sizes: Vec<(&str, &str)> = list["sizes"].as_array().unwrap().iter().map(|s| (s["name"].as_str().unwrap(), s["tier"].as_str().unwrap())).collect();
    assert_eq!(sizes, [("standard", "shared"), ("large", "shared"), ("xlarge", "shared"), ("vm", "vm"), ("vm-large", "vm")]);

    let made = w.create(json!({ "name": "box", "size": "vm", "env": { "ANTHROPIC_API_KEY": "sk-ant-owner-key" } })).await;
    let (id, machine) = (made["sandbox"]["id"].as_str().unwrap().to_string(), made["machine"]["id"].as_str().unwrap().to_string());
    assert_eq!((made["sandbox"]["size"]["tier"].as_str(), made["machine"]["sandbox"]["tier"].as_str()), (Some("vm"), Some("vm")));
    w.until(&id, "running", status_is("running")).await;
    let body = fleet.lock().creates[0].clone();
    assert_eq!(body["image"], IMAGE);
    assert_eq!(body["size"], json!({ "vcpus": 2, "memory_mb": 4096, "disk_gb": 8 }));
    // Without the workspace (no namespaces), what it makes is roll's own, unbilled account.
    assert_eq!((body["tier"].as_str(), body["home"].as_str(), body["account"].as_str()), (Some("vm"), Some("/home/roll"), Some("roll")));
    assert_eq!((&body["metadata"], &body["network"]), (&json!({ "roll_sandbox": id }), &json!({ "egress": "public" })));
    assert_eq!(body["env"]["ANTHROPIC_API_KEY"], "sk-ant-owner-key");
    let token = body["env"]["ROLL_AGENT_TOKEN"].as_str().unwrap().to_string();

    // Idle: asleep at the service (its memory checkpointed), not stopped.
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    let asleep = w.until(&id, "asleep", |s| s["stopped_reason"] == "idle").await;
    assert_eq!((asleep["status"].as_str(), asleep["desired"].as_str()), (Some("stopped"), Some("asleep")), "{asleep}");
    let (mid, m) = fleet.lock().of(&id);
    assert_eq!(m["state"], "sleeping");
    assert!(fleet.lock().asked(&mid, "stop").is_empty(), "slept, not stopped");
    assert_eq!(d.recv_or_close().await, Err(Some(1012)), "reconnect on wake");
    drop(d);
    w.wait_online(&machine, false).await;

    // A command wakes it with a plain start, and goes out once the daemon is back.
    let w = Arc::new(w);
    let path = format!("/v1/code/agents/acme/machines/{machine}/commands");
    let send = {
        let (w, path) = (w.clone(), path.clone());
        tokio::spawn(async move { w.req("POST", &path, Some(message("wake-1"))).await })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while fleet.lock().of(&id).1["state"] != "running" {
        assert!(Instant::now() < deadline, "never woken");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(fleet.lock().asked(&mid, "start"), [json!({})]);
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    match d.recv().await {
        Some(RelayFrame::Command { id, .. }) => assert_eq!(id, "wake-1"),
        other => panic!("expected the command, got {other:?}"),
    }
    d.send(&DaemonFrame::Reply { id: "wake-1".into(), result: Reply::Ok }).await;
    assert_eq!(send.await.unwrap().0, StatusCode::OK);
    // The service never saw anything but its own API.
    assert!(fleet.lock().calls.iter().all(|(c, _)| c.contains("/v1/machines")));
}

/// A start no server has room for says so, and is asked again until one has: nobody starts it a
/// second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_with_no_room_says_so_and_comes_up_once_there_is() {
    let (w, _, fleet) = machines_world(|_| {}).await;
    let made = w.create(json!({ "name": "box" })).await;
    let id = made["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&id, "running", status_is("running")).await;
    let one = |action: &str| format!("/v1/code/agents/acme/sandboxes/{id}/{action}");
    w.req("POST", &one("stop"), None).await;
    w.until(&id, "stopped", status_is("stopped")).await;

    fleet.lock().full = true;
    w.req("POST", &one("start"), None).await;
    let waiting = w.until(&id, "waiting for room", |s| s["error"].is_string()).await;
    assert_eq!((waiting["status"].as_str(), waiting["error"].as_str()), (Some("starting"), Some("Every server is full right now. It starts by itself as soon as there's room.")));
    // Stopped while it waits, it's stopped.
    w.req("POST", &one("stop"), None).await;
    let stopped = w.until(&id, "stopped while waiting", status_is("stopped")).await;
    assert_eq!(stopped["error"], Value::Null);

    w.req("POST", &one("start"), None).await;
    w.until(&id, "waiting again", |s| s["error"].is_string()).await;
    fleet.lock().full = false;
    let up = w.until(&id, "up by itself", status_is("running")).await;
    assert_eq!(up["error"], Value::Null);
}

/// A copy starts from its sandbox's disk with a machine, token and env of its own, says so to its
/// daemon, and waits by itself while that disk is still being saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_is_copied_with_a_machine_of_its_own() {
    let (w, _, fleet) = machines_world(|_| {}).await;
    let secrets = Arc::new(Reveals::default());
    w.a.code.set_secret_env(secrets.clone());
    let id = w.create_as("usr_ada", json!({ "name": "box", "size": "large", "env": { "ANTHROPIC_API_KEY": "sk-ant-owner-key" }, "secrets": { "project": "acme", "environment": "development" } })).await;
    w.until(&id, "running", status_is("running")).await;
    w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/stop"), None).await;
    w.until(&id, "stopped", status_is("stopped")).await;

    fleet.lock().saving = true;
    let copied = w.create(json!({ "name": "box-2", "copy_of": id })).await;
    let copy = copied["sandbox"]["id"].as_str().unwrap().to_string();
    assert_eq!((&copied["sandbox"]["copy_of"], &copied["sandbox"]["size"]["name"]), (&json!(id), &json!("large")));
    let waits = w.until(&copy, "waiting for the save", |s| s["error"].is_string()).await;
    assert_eq!(waits["status"], "creating");
    fleet.lock().saving = false;
    let up = w.until(&copy, "running", status_is("running")).await;
    assert_eq!(up["error"], Value::Null);
    {
        let f = fleet.lock();
        let ((source, _), (mine, _)) = (f.of(&id), f.of(&copy));
        assert_ne!(source, mine);
        let (theirs, own) = (&f.envs[&source], &f.envs[&mine]);
        assert_eq!((own.get("ROLL_AGENT_COPY"), theirs.get("ROLL_AGENT_COPY")), (Some(&json!("1")), None));
        assert_eq!(own["ROLL_AGENT_MACHINE"], copied["machine"]["id"]);
        assert_ne!(own["ROLL_AGENT_TOKEN"], theirs["ROLL_AGENT_TOKEN"]);
        // Its keys come along, the values from roll secrets read again for whoever copied them.
        assert_eq!((&own["ANTHROPIC_API_KEY"], &own["DATABASE_URL"]), (&json!("sk-ant-owner-key"), &json!("postgres://dev-only")));
    }
    secrets.removed.store(true, std::sync::atomic::Ordering::SeqCst);
    let late = w.create(json!({ "copy_of": id })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&late, "running", status_is("running")).await;
    {
        let f = fleet.lock();
        let own = &f.envs[&f.of(&late).0];
        assert_eq!((own.get("ANTHROPIC_API_KEY"), own.get("DATABASE_URL")), (Some(&json!("sk-ant-owner-key")), None));
    }

    // Another size, another owner's sandbox, and one that's gone.
    let refused = async |owner: &str, body: Value| w.a.req("POST", &format!("/v1/code/agents/{owner}/sandboxes"), Some(body), Some(ADMIN)).await.0.as_u16();
    assert_eq!(refused("acme", json!({ "copy_of": id, "size": "standard" })).await, 400);
    assert_eq!(refused("acme", json!({ "copy_of": id, "secrets": { "project": "acme", "environment": "development" } })).await, 400);
    assert_eq!(refused("other", json!({ "copy_of": id })).await, 404);
    assert_eq!(refused("acme", json!({ "copy_of": "sbx_none" })).await, 404);
}

/// The daemon's first hello brings a pending boot up to date without waiting for
/// the periodic sweep. Only the fleet can confirm that the sandbox is running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_hello_refreshes_a_pending_boot() {
    let w = world(|c| c.reconcile_every = Duration::from_secs(30)).await;
    w.mock.lock().hold_creating = true;
    let made = w.create(json!({ "name": "box" })).await;
    let id = made["sandbox"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let token = loop {
        {
            let mut f = w.mock.lock();
            if f.calls.iter().any(|(call, _)| call.starts_with("GET /v1/machines/m_")) {
                let (mid, _) = f.of(id);
                f.machines.get_mut(&mid).unwrap()["state"] = json!("running");
                break f.creates[0]["env"]["ROLL_AGENT_TOKEN"].as_str().unwrap().to_string();
            }
        }
        assert!(Instant::now() < deadline, "the fleet never received the create");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let (_daemon, _) = Daemon::connect(&w.url, &token).await;
    w.until(id, "connected sandbox", status_is("running")).await;
}

/// A start that reads copied secrets again sends only those keys (`env_change`): the owner's own
/// env and the machine token never go again, and a revoked copier's keys are unset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machines_start_sends_only_the_changed_env() {
    let (w, _, fleet) = machines_world(|_| {}).await;
    let secrets = Arc::new(Reveals::default());
    w.a.code.set_secret_env(secrets.clone());
    let id = w.create_as("usr_ada", json!({ "name": "box", "env": { "ANTHROPIC_API_KEY": "sk-ant-owner-key" }, "secrets": { "project": "acme", "environment": "development" } })).await;
    w.until(&id, "running", status_is("running")).await;
    let (mid, _) = fleet.lock().of(&id);
    let env = |k: &str| fleet.lock().envs[&mid].get(k).and_then(Value::as_str).map(str::to_string);
    assert_eq!(env("DATABASE_URL").as_deref(), Some("postgres://dev-only"));

    *secrets.rotated.lock() = Some("postgres://rotated".into());
    fleet.lock().machines.get_mut(&mid).unwrap()["image"] = json!(OLD);
    let (status, pending) = w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/update"), None).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    w.until(&id, "updated with fresh secrets", |s| s["image_pending"] == false && s["status"] == "running").await;
    let starts = fleet.lock().asked(&mid, "start");
    assert_eq!(starts.last().unwrap(), &json!({ "env_change": { "set": { "DATABASE_URL": "postgres://rotated" }, "unset": [] } }));
    assert_eq!(env("DATABASE_URL").as_deref(), Some("postgres://rotated"));

    secrets.removed.store(true, std::sync::atomic::Ordering::SeqCst);
    let s = w.restart(&id).await;
    assert!(s["secrets_dropped"].is_string(), "{s}");
    let starts = fleet.lock().asked(&mid, "start");
    assert_eq!(starts.last().unwrap(), &json!({ "env_change": { "set": {}, "unset": ["DATABASE_URL"] } }));
    assert_eq!(env("DATABASE_URL"), None);
    assert_eq!(env("ANTHROPIC_API_KEY").as_deref(), Some("sk-ant-owner-key"), "the owner's own env stays");
    assert!(env("ROLL_AGENT_TOKEN").is_some_and(|t| t.starts_with("rlm_")), "it keeps its machine token");
    let sent: String = starts.iter().map(Value::to_string).collect();
    assert!(!sent.contains("sk-ant-owner-key") && !sent.contains("rlm_"), "{sent}");
}

/// Deleting a sandbox deletes its machine (repeatable: a 404 is gone), and the sweep lists the
/// service's machines by roll's tag: a stray of a deleted sandbox goes; a machine being deleted,
/// or asked to be, and one roll didn't make are left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machines_are_deleted_and_strays_swept() {
    let (w, url, fleet) = machines_world(|_| {}).await;
    let ok = w.create(json!({ "name": "ok" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&ok, "running", status_is("running")).await;
    let gone = w.create(json!({ "name": "gone" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    w.until(&gone, "running", status_is("running")).await;
    let (gone_machine, _) = fleet.lock().of(&gone);
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/sandboxes/{gone}"), None).await.0, StatusCode::NO_CONTENT);
    assert!(!fleet.lock().machines.contains_key(&gone_machine));
    let b = machines_client(&url);
    b.delete(&gone_machine).await.expect("a repeat delete is fine");

    let stray = |id: &str, sandbox: Option<&str>, state: &str, desired: &str| {
        let metadata = sandbox.map_or(json!({}), |s| json!({ "roll_sandbox": s }));
        fleet.lock().machines.insert(id.into(), json!({ "id": id, "state": state, "desired": desired, "metadata": metadata }));
    };
    stray("m_late", Some(&gone), "running", "running");
    stray("m_going", Some(&gone), "running", "deleted");
    stray("m_deleting", Some(&gone), "deleting", "deleted");
    stray("m_mine", None, "running", "running");
    let tagged: Vec<String> = b.tagged().await.unwrap().into_iter().map(|t| t.backend_id).collect();
    assert!(tagged.contains(&"m_late".to_string()) && !tagged.iter().any(|t| ["m_going", "m_deleting", "m_mine"].contains(&t.as_str())), "{tagged:?}");
    assert_eq!(w.a.code.sweep_sandboxes().await, 1);
    let held: Vec<String> = fleet.lock().machines.keys().cloned().collect();
    assert!(!held.contains(&"m_late".to_string()) && held.contains(&"m_mine".to_string()), "{held:?}");
    assert_eq!(w.sandbox(&ok).await.unwrap()["status"], "running");
}

/// The machines client on its own: a lost create is found by roll's id; a sleeping machine is
/// stopped before a start that changes its env (its memory checkpoint holds the old values); a
/// wrong key is a clear, key-free error; huge answers are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_machines_client_restarts_for_new_env_and_keeps_its_key() {
    let (url, fleet) = fleet().await;
    let b = machines_client(&url);
    let spec = SandboxSpec { id: "sbx_1".into(), name: "box".into(), size: default_sizes()[0].clone(), env: [("ROLL_AGENT_TOKEN".to_string(), "rlm_x".to_string())].into(), account: String::new(), copy_of: None, unset: Vec::new() };
    let id = b.create(&spec).await.unwrap();
    assert_eq!(b.create(&spec).await.unwrap(), id, "found again, not made twice");
    assert_eq!(fleet.lock().creates.len(), 1);
    b.sleep(&id).await.unwrap();
    assert_eq!(b.status(&id).await.unwrap(), BackendState::Sleeping);
    let change = EnvChange { set: [("DATABASE_URL".to_string(), "postgres://x".to_string())].into(), unset: vec![] };
    assert!(b.start_with(&id, &spec, &change).await.unwrap());
    let actions: Vec<String> = fleet.lock().calls.iter().filter(|(c, _)| c.starts_with("POST /v1/machines/m_")).map(|(c, _)| c.rsplit('/').next().unwrap().to_string()).collect();
    assert_eq!(actions, ["sleep", "start"]);
    assert_eq!(b.update_image(&id, &spec, true).await.unwrap(), BackendImage { name: IMAGE.into(), pending: false });
    assert_eq!(fleet.lock().envs[&id]["DATABASE_URL"], "postgres://x");
    // A start that doesn't apply (it runs) is worth trying again, not a failure.
    assert!(matches!(b.start(&id).await, Err(BackendError::Transient(_))));

    let mut cfg = machines_config(&url);
    cfg.api_key = "mk_wrong_key".into();
    let e = Machines::new(cfg).unwrap().status(&id).await.unwrap_err().to_string();
    assert!(e.contains("ROLL_MACHINES_API_KEY") && !e.contains("mk_"), "{e}");

    let router = Router::new().route("/v1/machines", get(|| async { "x".repeat(17 << 20) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let big = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    assert!(machines_client(&big).find("sbx_x").await.unwrap_err().to_string().contains("more than"));
    assert!(matches!(machines_client("http://127.0.0.1:1").status("m_1").await, Err(BackendError::Transient(_))));
}

/// Looking at every sandbox at once can go over roll's request rate on the machines service: a
/// refused call waits and is asked again, so nobody reads that their sandbox's host is gone. A
/// service that keeps refusing is still an error, and a plan's own limit isn't waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_over_the_machines_request_rate_waits_and_is_asked_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    async fn service(refusals: usize, limit: Option<&'static str>) -> (String, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let n = asked.clone();
        let router = Router::new().route(
            "/v1/machines/{id}",
            get(move |Path(id): Path<String>| async move {
                if n.fetch_add(1, Ordering::SeqCst) < refusals {
                    let body = json!({ "error": { "code": "rate_limited", "message": "too many requests; retry in 1 s", "limit": limit } });
                    return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], Json(body)).into_response();
                }
                Json(json!({ "id": id, "state": "running", "desired": "running", "image": IMAGE })).into_response()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (url, asked)
    }
    let (url, asked) = service(2, None).await;
    assert_eq!(machines_client(&url).status("m_1").await.unwrap(), BackendState::Running);
    assert_eq!(asked.load(Ordering::SeqCst), 3);

    let (url, asked) = service(usize::MAX, None).await;
    assert!(matches!(machines_client(&url).status("m_1").await, Err(BackendError::Transient(_))));
    assert_eq!(asked.load(Ordering::SeqCst), 5);

    let (url, asked) = service(usize::MAX, Some("creates_per_minute")).await;
    assert!(matches!(machines_client(&url).status("m_1").await, Err(BackendError::Limited(..))));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

/// roll's machines' prices are roll billing's list prices (the backend keeps none): a `standard`
/// is $0.0066 an hour ($4.818 a 730-hour month) and a `vm` $0.0162 (its disk alone, $0.0008, asleep), with no
/// markup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machines_prices_are_their_list_prices() {
    use code_control::pricing::{Amount, Markup, Rate};
    let sizes = machines_sizes();
    let (standard, vm) = (list_price(&sizes[0]), list_price(&sizes[3]));
    assert_eq!((standard.running, standard.stopped), (6_600_000, 800_000));
    assert_eq!((vm.running, vm.stopped), (16_200_000, 800_000));
    // A month at the hourly rate is exact: an hour is a whole number of nano-dollars.
    let month = |cost| Rate { cost, markup: Markup(0) }.over(730 * 3_600_000);
    assert_eq!(month(standard.running), Amount { cost: 4_818_000_000, price: 4_818_000_000 });
    assert_eq!(month(vm.running), Amount { cost: 11_826_000_000, price: 11_826_000_000 });
    assert_eq!(month(standard.stopped), Amount { cost: 584_000_000, price: 584_000_000 });

    let (w, _, _fleet) = machines_world(|_| {}).await;
    let (_, list) = w.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
    let hourly = |name: &str| list["sizes"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap()["hourly"].clone();
    assert_eq!(hourly("standard"), json!({ "running": { "price_usd": 0.0066 }, "stopped": { "price_usd": 0.0008 } }));
    assert_eq!(hourly("vm"), json!({ "running": { "price_usd": 0.0162 }, "stopped": { "price_usd": 0.0008 } }));
}

/// `ROLL_MACHINES_API_KEY` makes the machines backend the default, with its
/// sizes and no money of its own (no markup, rates or size costs: roll billing's prices); no
/// region (there are none); its image must be pinned by digest, and a newer one is read from
/// `ROLL_MACHINES_IMAGE_FROM` (else `ROLL_SWAP_SOURCE`); a `vm` size runs only there, and
/// there a size's disk is at most what machines allows its memory (64 GB up to 4 GB of memory).
#[test]
fn machines_config_from_the_environment() {
    let env = |pairs: Vec<(&'static str, String)>| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let both = vec![("ROLL_MACHINES_API_KEY", MK.to_string()), ("ROLL_MACHINES_IMAGE", IMAGE.to_string())];
    let c = SandboxConfig::from_lookup(env(both.clone())).unwrap();
    let Some(BackendConfig::Machines(m)) = &c.backend else { panic!("{:?}", c.backend) };
    assert_eq!((m.url.as_str(), m.image.as_str()), ("https://machines.roll.sh", IMAGE));
    assert_eq!((c.markup().0, c.sizes()), (0, machines_sizes()));
    assert!(!format!("{c:?}").contains(MK), "the key never shows in Debug output");
    let mut more = both.clone();
    more.push(("ROLL_MACHINES_URL", "http://127.0.0.1:9".to_string()));
    let c = SandboxConfig::from_lookup(env(more.clone())).unwrap();
    assert!(matches!(&c.backend, Some(BackendConfig::Machines(m)) if m.url == "http://127.0.0.1:9"));
    for money in [("ROLL_SANDBOX_MARKUP_PERCENT", "15"), ("ROLL_SANDBOX_RATES", "vcpu=0.001,memory_gb=0.001"), ("ROLL_SANDBOX_SIZES", "small=2:4:8:1.5")] {
        let mut e = more.clone();
        e.push((money.0, money.1.to_string()));
        let err = SandboxConfig::from_lookup(env(e)).unwrap_err().to_string();
        assert!(err.contains(money.0) && err.contains("roll billing"), "{err}");
    }

    // The image: needed, and pinned by digest.
    for image in [None, Some("ghcr.io/roll-sh/agent:latest"), Some("ghcr.io/roll-sh/agent@sha256:abc")] {
        let mut e = vec![("ROLL_MACHINES_API_KEY", MK.to_string())];
        e.extend(image.map(|i| ("ROLL_MACHINES_IMAGE", i.to_string())));
        let err = SandboxConfig::from_lookup(env(e)).unwrap_err().to_string();
        assert!(err.contains("ROLL_MACHINES_IMAGE") && !err.contains(MK), "{err}");
    }
    assert!(SandboxConfig::from_lookup(env(vec![("ROLL_SANDBOX_BACKEND", "machines".into()), ("ROLL_MACHINES_IMAGE", IMAGE.into())])).is_err(), "needs its key");
    // Where the deploy publishes a newer one: its own setting, else the fleet's releases, else none.
    let from = |extra: Vec<(&'static str, String)>| {
        let c = SandboxConfig::from_lookup(env(both.iter().cloned().chain(extra).collect())).unwrap();
        let Some(BackendConfig::Machines(m)) = c.backend else { panic!() };
        m.image_from
    };
    assert_eq!(from(vec![]), None);
    assert_eq!(from(vec![("ROLL_SWAP_SOURCE", "s3://fleet".into())]).as_deref(), Some("s3://fleet"));
    assert_eq!(from(vec![("ROLL_SWAP_SOURCE", "s3://fleet".into()), ("ROLL_MACHINES_IMAGE_FROM", "s3://pins/x".into())]).as_deref(), Some("s3://pins/x"));

    // A vm size runs only on roll's machines.
    let sizes = ("ROLL_SANDBOX_SIZES", "small=2:4:8, box=2:4:8@vm".to_string());
    let err = SandboxConfig::from_lookup(env(vec![("ROLL_SANDBOX_BACKEND", "docker".into()), sizes.clone()])).unwrap_err().to_string();
    assert!(err.contains("vm") && err.contains("docker"), "{err}");
    let mut on_machines = both;
    on_machines.push(sizes);
    let c = SandboxConfig::from_lookup(env(on_machines.clone())).unwrap();
    assert_eq!(c.sizes().iter().map(|s| s.tier).collect::<Vec<_>>(), [Tier::Shared, Tier::Vm]);
    // There a disk is at most what machines allows its memory: a 2/4 takes 64 GB.
    on_machines.retain(|(k, _)| *k != "ROLL_SANDBOX_SIZES");
    on_machines.push(("ROLL_SANDBOX_SIZES", "small=2:4:64, big=2:4:65".to_string()));
    let err = SandboxConfig::from_lookup(env(on_machines)).unwrap_err().to_string();
    assert!(err.contains("big") && err.contains("64 GB"), "{err}");
    // Other backends keep today's sizes and markup.
    let c = SandboxConfig::from_lookup(env(vec![("ROLL_SANDBOX_BACKEND", "docker".into())])).unwrap();
    assert_eq!((c.markup().0, c.sizes()), (20, default_sizes()));
}

// ── billing on roll's machines: accounts, spend caps and plan limits ──

/// Whose namespace owners and projects are, as rolld's workspace would say (the test moves them).
#[derive(Default)]
struct Spaces {
    owners: Mutex<BTreeMap<String, String>>,
    projects: Mutex<BTreeMap<String, String>>,
    /// Accounts the directory calls roll's own (asked when roll billing is off).
    roll_own: Mutex<std::collections::BTreeSet<String>>,
}

impl code_control::agents::sandbox::Namespaces for Spaces {
    fn owner(&self, owner_id: &str) -> Result<String, String> {
        Ok(self.owners.lock().get(owner_id).cloned().unwrap_or_default())
    }
    fn project(&self, project: &str) -> Result<Option<String>, String> {
        Ok(self.projects.lock().get(project).cloned())
    }
    fn roll_own(&self, account: &str) -> Result<bool, String> {
        Ok(self.roll_own.lock().contains(account))
    }
}

/// Stripe isn't asked anything here (no checkout, no invoice).
struct NoStripe;

#[async_trait::async_trait]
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
    async fn charge(&self, _: &roll_billing::stripe::Charge) -> Result<roll_billing::stripe::Charged, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
    async fn customer_of(&self, _: &str) -> Result<Option<String>, roll_billing::stripe::StripeError> {
        Err(roll_billing::stripe::StripeError("not in this test".into()))
    }
}

struct NoOrgs;

impl roll_billing::Directory for NoOrgs {
    fn org_id(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// roll's own org, as rolld's directory says it (the org holding roll's own names).
    fn internal(&self, account: &str) -> Result<Option<roll_billing::Internal>, String> {
        Ok((account == "org_roll").then_some(roll_billing::Internal::Roll))
    }
}

/// roll with sandboxes on the mock machines service and roll billing (its quotas go to the same
/// mock), the acme owner in namespace `namespace`.
struct Billed {
    w: World,
    fleet: F,
    billing: Arc<roll_billing::Billing>,
    spaces: Arc<Spaces>,
    /// roll billing's own database.
    db: code_sql::Db,
    _dir: tempfile::TempDir,
}

async fn billed(namespace: &str) -> Billed {
    billed_with(namespace, |_| {}).await
}

async fn billed_with(namespace: &str, f: impl FnOnce(&mut SandboxConfig)) -> Billed {
    let (w, url, fleet) = machines_world(f).await;
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("billing.db")), "billing").unwrap();
    let api = roll_billing::machines::Http::new(roll_billing::machines::MachinesConfig { url, api_key: MK.into(), timeout: Duration::from_secs(5) }).unwrap();
    let stripe = roll_billing::StripeSetup { api: Arc::new(NoStripe), webhook_secret: "whsec_test".into(), prices: BTreeMap::new() };
    let billing = roll_billing::Billing::open(db.clone(), roll_billing::Config::new(stripe, Some(Arc::new(api)), "https://roll.test"), Arc::new(NoOrgs), Arc::new(roll_billing::Alone)).unwrap();
    let spaces = Arc::new(Spaces::default());
    spaces.owners.lock().insert(w.a.code.owner_or_404("acme").unwrap().id, namespace.into());
    w.a.code.set_sandbox_billing(spaces.clone(), Some(billing.clone()));
    Billed { w, fleet, billing, spaces, db, _dir: dir }
}

impl Billed {
    /// Where `call` (`METHOD /path`) is in the mock's log.
    fn at(&self, call: &str) -> Option<usize> {
        self.fleet.lock().calls.iter().position(|(c, _)| c == call)
    }
}

/// An org's sandbox is made in the org's account, and roll billing set that account's quotas at
/// machines before its first machine was made there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orgs_sandbox_is_made_in_the_orgs_account() {
    let b = billed("org_acme").await;
    let id = b.w.create(json!({ "name": "box" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    let s = b.w.until(&id, "running", status_is("running")).await;
    assert_eq!((s["account"].as_str(), &s["plan_limit"]), (Some("org_acme"), &Value::Null), "{s}");
    assert_eq!(b.fleet.lock().creates[0]["account"], "org_acme");
    let (quotas, create) = (b.at("PUT /v1/accounts/org_acme/quotas").expect("its quotas"), b.at("POST /v1/machines").unwrap());
    assert!(quotas < create, "the account's quotas before its first machine");
}

/// Asleep is free up to the plan's (free: 16 GB): the list says how much, and a sandbox's month
/// leaves it out, as roll billing's statement does. Past it, or where billing charges nothing for
/// sandboxes, it's the list price.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sleeping_sandbox_is_free_up_to_the_plans() {
    let b = billed("org_acme").await;
    let id = b.w.create(json!({ "name": "box" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    let (_, list) = b.w.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
    assert_eq!(list["asleep_free_gb"], 16, "{list}");
    // 10 hours running ($0.066) and 500 asleep ($0.40) of a standard sandbox's 8 GB.
    let hour = 3_600_000i64;
    let owner = b.w.a.code.owner_or_404("acme").unwrap().id;
    let month = async |asleep: i64| {
        let price = 10 * 6_600_000 + asleep * 800_000;
        b.w.a.code.db.sql().execute(
            "INSERT INTO agent_sandbox_usage (sandbox_id, month, owner_id, size, running_ms, stopped_ms, cost_nanos, price_nanos) VALUES (?, '2026-10', ?, 'standard', ?, ?, ?, ?) \
             ON CONFLICT (sandbox_id, month) DO UPDATE SET stopped_ms = excluded.stopped_ms, price_nanos = excluded.price_nanos",
            code_sql::params![id, owner, 10 * hour, asleep * hour, price, price],
        ).unwrap();
        b.w.req("GET", "/v1/code/agents/acme/sandboxes/usage?month=2026-10", None).await.1["totals"]["price_usd"].as_f64().unwrap()
    };
    assert_eq!(month(500).await, 0.066);
    // 16 GB for October's 744 hours is 8 GB for 1,488: half of 2,976 is charged.
    assert_eq!(month(2_976).await, 0.066 + 1.1904);

    let (w, _, _) = machines_world(|_| {}).await;
    assert_eq!(w.req("GET", "/v1/code/agents/acme/sandboxes", None).await.1["asleep_free_gb"], Value::Null);
}

/// The list is asked for all the time (each command of `roll sandbox`, the canvas): it reads as often for
/// forty sandboxes as for one, from roll code's database and from billing's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_reads_no_more_for_more_sandboxes() {
    let b = billed_with("org_acme", |c| c.reconcile_every = Duration::from_secs(600)).await;
    let id = b.w.create(json!({ "name": "box", "temporary": { "idle_minutes": 40 } })).await["sandbox"]["id"].as_str().unwrap().to_string();
    b.w.until(&id, "running", status_is("running")).await;
    let db = b.w.a.code.db.sql();
    db.execute("UPDATE agent_sandboxes SET disk_max_gb = 20 WHERE id = ?", [&id]).unwrap();
    let list = async || {
        // The reconciler reads too: the least of a few.
        let mut least = (u64::MAX, u64::MAX);
        let mut v = Value::Null;
        for _ in 0..5 {
            let before = (db.reads(), b.db.reads());
            v = b.w.req("GET", "/v1/code/agents/acme/sandboxes", None).await.1;
            least = (least.0.min(db.reads() - before.0), least.1.min(b.db.reads() - before.1));
        }
        (least, v["sandboxes"].as_array().unwrap().clone())
    };
    if db.backend() != code_sql::Backend::Sqlite {
        // (Only SQLite counts.)
        return;
    }
    let (one, first) = list().await;
    assert_eq!((first.len(), &first[0]["idle_minutes"]), (1, &json!(40)), "{first:?}");
    let columns = |table: &str| -> Vec<String> { db.query(&format!("SELECT name FROM pragma_table_info('{table}')"), (), |r| r.get(0)).unwrap() };
    for (table, own) in [("agent_machines", &["id", "token_hash"][..]), ("agent_sandboxes", &["id", "machine_id", "nonce"][..])] {
        let columns = columns(table);
        for n in 0..39 {
            let from: Vec<String> = columns.iter().map(|c| if own.contains(&c.as_str()) { format!("{c} || '_{n}'") } else { c.clone() }).collect();
            db.execute(&format!("INSERT INTO {table} ({}) SELECT {} FROM {table} ORDER BY created_at, rowid LIMIT 1", columns.join(", "), from.join(", ")), ()).unwrap();
        }
    }
    let (forty, all) = list().await;
    assert_eq!(all.len(), 40);
    assert!(all.iter().all(|s| s["disk_limit_gb"] == first[0]["disk_limit_gb"] && s["idle_minutes"] == 40), "{all:?}");
    assert_eq!(one, forty, "reads (roll code's, billing's) for one sandbox and for forty");
}

/// At startup an agents lease can arrive before the workspace. A pending create
/// waits for the namespace instead of provisioning in roll's account and moving.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_create_waits_for_the_workspace() {
    let w = world(|c| {
        c.wait_for_namespaces = true;
        c.reconcile_every = Duration::from_secs(30);
    })
    .await;
    let made = w.create(json!({ "name": "box" })).await;
    let id = made["sandbox"]["id"].as_str().unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(w.mock.lock().creates.is_empty());
    let spaces = Arc::new(Spaces::default());
    spaces.owners.lock().insert(w.a.code.owner_or_404("acme").unwrap().id, "org_acme".into());
    w.a.code.set_sandbox_billing(spaces, None);
    w.until(id, "running", status_is("running")).await;
    let fleet = w.mock.lock();
    assert_eq!(fleet.creates[0]["account"], "org_acme");
    assert!(!fleet.calls.iter().any(|(call, _)| call.ends_with("/account")));
}

/// A reached spend cap answers the create 402 `spend_cap_reached`, naming the limit and the
/// account, and nothing is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reached_spend_cap_refuses_a_sandbox_with_402() {
    let b = billed("org_acme").await;
    let spent = roll_billing::Usage {
        key: "machines:test:1".into(),
        account: "org_acme".into(),
        product: "machines".into(),
        resource: "m_before".into(),
        description: "a month of machines".into(),
        quantity: 1.0,
        unit: "month".into(),
        amount_nanos: 1_000_000_000_000,
        asleep_gb_ms: 0,
        at_ms: b.billing.now(),
        floor: None,
    };
    b.billing.record(&[spent]).await.unwrap();
    let (status, v) = b.w.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "name": "box" }))).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert_eq!((v["code"].as_str(), v["plan_limit"]["limit"].as_str(), v["plan_limit"]["account"].as_str()), (Some("spend_cap_reached"), Some("spend_cap"), Some("org_acme")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("spend cap"), "{v}");
    assert!(b.fleet.lock().creates.is_empty());
}

/// roll's own account (billing's `internal` plan) has no per-owner limit on sandboxes past what an
/// owner may have of machines, and no spend cap; a customer's account keeps the server's limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rolls_own_account_is_held_to_no_sandbox_limit() {
    let b = billed_with("org_roll", |c| c.max_per_owner = 1).await;
    let spent = roll_billing::Usage {
        key: "machines:test:roll".into(),
        account: "org_roll".into(),
        product: "machines".into(),
        resource: "m_before".into(),
        description: "a month of machines".into(),
        quantity: 1.0,
        unit: "month".into(),
        amount_nanos: 1_000_000_000_000,
        asleep_gb_ms: 0,
        at_ms: b.billing.now(),
        floor: None,
    };
    b.billing.record(&[spent]).await.unwrap();
    b.w.create(json!({ "name": "one" })).await;
    b.w.create(json!({ "name": "two" })).await;
    let (_, v) = b.w.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
    assert_eq!((v["max"].as_u64(), v["sandboxes"].as_array().map(Vec::len)), (Some(code_control::agents::store::MAX_MACHINES as u64), Some(2)), "{v}");
    // The owner is a customer's now: the server's limit holds again.
    let acme = b.w.a.code.owner_or_404("acme").unwrap().id;
    b.spaces.owners.lock().insert(acme, "org_acme".into());
    let (status, v) = b.w.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "name": "three" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

/// Without roll billing (no Stripe) roll's own account still has no sandbox limit: the directory
/// says who it is (an admin's own, roll's org), asked on every read; a customer's keeps the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rolls_own_account_has_no_sandbox_limit_without_billing() {
    let (w, _, _) = machines_world(|c| c.max_per_owner = 1).await;
    let spaces = Arc::new(Spaces::default());
    spaces.owners.lock().insert(w.a.code.owner_or_404("acme").unwrap().id, "usr_admin".into());
    spaces.roll_own.lock().insert("usr_admin".into());
    w.a.code.set_sandbox_billing(spaces.clone(), None);
    w.create(json!({ "name": "one" })).await;
    w.create(json!({ "name": "two" })).await;
    let (_, v) = w.req("GET", "/v1/code/agents/acme/sandboxes", None).await;
    assert_eq!((v["max"].as_u64(), v["unlimited"].as_bool()), (Some(code_control::agents::store::MAX_MACHINES as u64), Some(true)), "{v}");
    // No longer an admin: the server's limit holds at once.
    spaces.roll_own.lock().clear();
    let (status, v) = w.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "name": "three" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

/// Machines' 429 `limit_reached` keeps the sandbox creating with the plan limit named (which,
/// whose, and when it's tried again), and it isn't tried again before its Retry-After.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plan_limit_from_machines_is_kept_with_its_limit() {
    let b = billed("org_acme").await;
    b.fleet.lock().on_create.push((StatusCode::TOO_MANY_REQUESTS, json!({ "code": "limit_reached", "message": "awake 3 of 3", "limit": "awake" }), Some(60)));
    let id = b.w.create(json!({ "name": "box" })).await["sandbox"]["id"].as_str().unwrap().to_string();
    let s = b.w.until(&id, "its plan limit", |s| !s["plan_limit"].is_null()).await;
    assert_eq!(s["status"], "creating", "{s}");
    assert_eq!(s["plan_limit"], json!({ "code": "limit_reached", "limit": "awake", "account": "org_acme", "retry_after": 60 }));
    assert!(s["error"].as_str().unwrap().contains("awake"), "{s}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(b.fleet.lock().creates.len(), 1, "held back until its Retry-After");
    assert_eq!(b.w.sandbox(&id).await.unwrap()["plan_limit"]["limit"], "awake");
}

/// A sandbox made for a person's project bills them; once the project moves into an org, its
/// machine moves to the org's account (`PUT …/account`, the org's quotas set first). A project
/// of another namespace is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_moved_into_an_org_moves_its_machines_account() {
    let b = billed("usr_ada").await;
    b.spaces.projects.lock().extend([("prj_ada".to_string(), "usr_ada".to_string()), ("prj_other".to_string(), "org_other".to_string())]);
    let (status, v) = b.w.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "name": "box", "project": "prj_other" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    let made = b.w.create(json!({ "name": "box", "project": "prj_ada" })).await;
    let id = made["sandbox"]["id"].as_str().unwrap().to_string();
    assert_eq!(made["sandbox"]["project"], "prj_ada");
    let s = b.w.until(&id, "running", status_is("running")).await;
    assert_eq!(s["account"], "usr_ada");
    let (mid, m) = b.fleet.lock().of(&id);
    assert_eq!(m["account"], "usr_ada");

    b.spaces.projects.lock().insert("prj_ada".into(), "org_acme".into());
    b.w.a.code.sandbox_project_moved("prj_ada");
    let s = b.w.until(&id, "moved", |s| s["account"] == "org_acme").await;
    assert_eq!((s["status"].as_str(), &s["error"]), (Some("running"), &Value::Null), "{s}");
    assert_eq!(b.fleet.lock().machines[&mid]["account"], "org_acme");
    let moved = b.at(&format!("PUT /v1/machines/{mid}/account")).expect("moved");
    assert!(b.at("PUT /v1/accounts/org_acme/quotas").is_some_and(|q| q < moved), "the org's quotas before the move");
    assert_eq!(b.fleet.lock().calls[moved].1, json!({ "account": "org_acme" }));
}

// ── previews (`src/agents/sandbox/ports.rs`) ──

/// A daemon that opens the relay's streams to ports: each goes to the app on `app`, whatever its
/// port, but 4000, where nothing runs.
async fn opens_ports(mut d: Daemon, app: u16) {
    use agent_proto::{TunnelFrame, TunnelTarget};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TunnelFrame>();
    let mut open = std::collections::HashMap::new();
    loop {
        tokio::select! {
            f = d.recv_any() => match f {
                Err(TunnelFrame::Open { stream, open: o }) if o.target == TunnelTarget::Port(4000) => d.send_tunnel(&TunnelFrame::close(stream, "nothing is running on port 4000")).await,
                Err(TunnelFrame::Open { stream, .. }) => {
                    let (mut r, w) = tokio::net::TcpStream::connect(("127.0.0.1", app)).await.unwrap().into_split();
                    open.insert(stream, w);
                    d.send_tunnel(&TunnelFrame::Opened { stream }).await;
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0; 8192];
                        while let Ok(n @ 1..) = r.read(&mut buf).await {
                            let _ = tx.send(TunnelFrame::Data { stream, bytes: buf[..n].to_vec() });
                        }
                        let _ = tx.send(TunnelFrame::End { stream });
                    });
                }
                Err(TunnelFrame::Data { stream, bytes }) => {
                    if let Some(w) = open.get_mut(&stream) {
                        w.write_all(&bytes).await.unwrap();
                        d.send_tunnel(&TunnelFrame::Window { stream, bytes: bytes.len() as u32 }).await;
                    }
                }
                Err(TunnelFrame::End { stream } | TunnelFrame::Close { stream, .. }) => {
                    open.remove(&stream);
                }
                _ => {}
            },
            Some(f) = rx.recv() => d.send_tunnel(&f).await,
        }
    }
}

/// What an app on the sandbox is asked with, and a socket that answers what it's sent.
async fn an_app() -> u16 {
    use axum::extract::ws::WebSocketUpgrade;
    let said = |h: HeaderMap| async move {
        let of = |n: &str| h.get(n).and_then(|v| v.to_str().ok()).unwrap_or("-").to_string();
        format!("{} {} {}", of("host"), of("cookie"), of("origin"))
    };
    let echo = |ws: WebSocketUpgrade| async move {
        ws.on_upgrade(|mut s| async move {
            while let Some(Ok(m)) = s.recv().await {
                if s.send(m).await.is_err() {
                    return;
                }
            }
        })
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = Router::new().route("/", get(said)).route("/live", get(echo)).route("/login", get(|| async { (StatusCode::FOUND, [("location", "http://localhost:3000/")]) }));
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    port
}

/// What runs on a sandbox's port opens at its own address: only for people of the sandbox's
/// owner, through a ticket bound to their browser, until it's shared; the app reads it's on
/// localhost, and its live reload's socket works.
#[tokio::test(flavor = "multi_thread")]
async fn a_sandboxs_port_opens_in_a_browser() {
    use axum::body::Body;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    let mut w = world(|_| {}).await;
    w.a.router = w.a.router.clone().layer(axum::middleware::from_fn_with_state(w.a.code.clone(), code_control::agents::sandbox::ports::route));
    let (id, machine, token) = w.running().await;
    let (d, _) = Daemon::connect(&w.url, &token).await;
    w.wait_online(&machine, true).await;
    tokio::spawn(opens_ports(d, an_app().await));
    let short = machine.strip_prefix("mch_").unwrap();
    let info = w.machine(&machine).await.unwrap()["sandbox"].clone();
    assert_eq!((info["preview"].as_str(), &info["public_ports"]), (Some(format!("https://sbx-{short}-{{port}}.roll.site").as_str()), &Value::Null));

    let get = |port: u16, path: &str, headers: &[(&str, &str)]| {
        let mut r = axum::http::Request::get(path).header("host", format!("sbx-{short}-{port}.roll.site"));
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        let sent = w.a.router.clone();
        let r = r.body(Body::empty()).unwrap();
        async move {
            let r = tower::ServiceExt::oneshot(sent, r).await.unwrap();
            let (status, h) = (r.status(), r.headers().clone());
            (status, h, String::from_utf8(axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap())
        }
    };
    let cookies = |h: &HeaderMap| h.get_all("set-cookie").iter().map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string()).collect::<Vec<_>>();
    let page = ("accept", "text/html");

    // Nobody it knows: a page goes to roll to sign in, anything else is told.
    let (s, h, _) = get(3000, "/?a=1", &[page]).await;
    let to = url::Url::parse(h["location"].to_str().unwrap()).unwrap();
    let asked: BTreeMap<String, String> = to.query_pairs().into_owned().collect();
    assert_eq!((s, to.path(), asked["to"].as_str()), (StatusCode::FOUND, "/dashboard/agents/visit", format!("https://sbx-{short}-3000.roll.site/?a=1").as_str()));
    let state = cookies(&h)[0].clone();
    assert_eq!(get(3000, "/", &[]).await.0, StatusCode::UNAUTHORIZED);

    // A ticket is a signed-in person's who manages the owner, never a token's.
    let visit = json!({ "to": asked["to"], "state": asked["state"] });
    assert_eq!(w.req("POST", "/v1/code/sandboxes/visit", Some(visit.clone())).await.0, StatusCode::FORBIDDEN);
    let ticket = |owner: &str| {
        let own = w.a.code.owner_or_404(owner).unwrap().id;
        let mut r = axum::http::Request::post("/v1/code/sandboxes/visit").header("content-type", "application/json").body(Body::from(visit.to_string())).unwrap();
        r.extensions_mut().insert(roll_auth::SignedIn { user: "usr_1".into(), handle: "ada".into(), admin: false, code_owner: Some(own), fresh_until: 0, session: "ses_1".into() });
        let sent = w.a.router.clone();
        async move {
            let r = tower::ServiceExt::oneshot(sent, r).await.unwrap();
            let s = r.status();
            let v: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
            (s, v["url"].as_str().unwrap_or_default().replace(&format!("https://sbx-{short}-3000.roll.site"), ""))
        }
    };
    assert_eq!(ticket("other").await.0, StatusCode::NOT_FOUND);
    let (s, back) = ticket("acme").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(get(3000, &back, &[page, ("cookie", "__Host-roll_sandbox_state=another")]).await.0, StatusCode::UNAUTHORIZED, "only in the browser it began in");
    let (_, back) = ticket("acme").await;
    let (s, h, _) = get(3000, &back, &[page, ("cookie", &state)]).await;
    assert_eq!((s, h["location"].to_str().unwrap()), (StatusCode::FOUND, "/?a=1"));
    assert_eq!(get(3000, &back, &[page, ("cookie", &state)]).await.0, StatusCode::UNAUTHORIZED, "once");
    let session = cookies(&h)[0].clone();

    // In: the app reads localhost, and never roll's cookie.
    let theirs = format!("{session}; theme=dark");
    let own = format!("https://sbx-{short}-3000.roll.site");
    for _ in 0..3 {
        let (s, h, body) = get(3000, "/", &[page, ("cookie", &theirs), ("origin", &own)]).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "localhost:3000 theme=dark http://localhost:3000"));
        assert_eq!(h["cdn-cache-control"], "no-store");
    }
    assert_eq!(get(3000, "/login", &[("cookie", &theirs)]).await.1["location"], format!("{own}/"));
    assert_eq!(get(3000, "/", &[("cookie", &theirs), ("origin", "https://evil.roll.site")]).await.0, StatusCode::FORBIDDEN);
    assert_eq!(get(5173, "/", &[page, ("cookie", &theirs)]).await.0, StatusCode::FOUND, "another port is another page");
    assert_eq!(w.a.send(axum::http::Request::get("/").header("host", "sbx-nope-3000.roll.site").body(Body::empty()).unwrap()).await.status(), StatusCode::NOT_FOUND);

    // Shared: anyone with the address, a live reload's socket too.
    let ports = |p: u16| format!("/v1/code/agents/acme/sandboxes/{id}/ports/{p}");
    for p in [3000, 4000] {
        assert_eq!(w.req("PUT", &ports(p), Some(json!({ "public": true }))).await.0, StatusCode::OK);
    }
    assert_eq!(w.machine(&machine).await.unwrap()["sandbox"]["public_ports"], json!([3000, 4000]));
    assert_eq!(get(3000, "/", &[]).await.2, "localhost:3000 - -");
    let (s, _, body) = get(4000, "/", &[page]).await;
    assert!(s == StatusCode::BAD_GATEWAY && body.contains("Nothing is running on port 4000"), "{s} {body}");
    let mut ask = format!("{}/live", w.a.serve().await.replace("http://", "ws://")).into_client_request().unwrap();
    ask.headers_mut().insert("host", format!("sbx-{short}-3000.roll.site").parse().unwrap());
    let (mut live, _) = tokio_tungstenite::connect_async(ask).await.unwrap();
    live.send(Message::text("changed")).await.unwrap();
    assert_eq!(live.next().await.unwrap().unwrap(), Message::text("changed"));

    let (s, v) = w.req("PUT", &ports(3000), Some(json!({ "public": false }))).await;
    assert_eq!((s, &v["public_ports"]), (StatusCode::OK, &json!([4000])));
    assert_eq!(get(3000, "/", &[page]).await.0, StatusCode::FOUND, "private again");
}

/// A command run on a sandbox from outside, as `roll sandbox` and the MCP tools do: a folder goes
/// there, a command runs in it, its output is read by offset, it's stopped, and what it made comes
/// back. An older daemon is told apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_runs_on_a_sandbox_from_outside() {
    use axum::body::Body;
    let w = world(|_| {}).await;
    let (id, machine, token) = w.running().await;
    let (d, _) = Daemon::connect(&w.url, &token).await;
    w.wait_online(&machine, true).await;
    let service = Arc::new(agent_host::runs::Runs::default()).port().await.unwrap();
    tokio::spawn(opens_ports(d, service));
    let base = format!("/v1/code/agents/acme/sandboxes/{id}");
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("app").to_string_lossy().into_owned();
    let bytes = |method: &str, path: String, body: Vec<u8>| {
        let req = axum::http::Request::builder().method(method).uri(path).header("authorization", format!("Bearer {}", w.owner)).body(Body::from(body)).unwrap();
        let sent = w.a.send(req);
        async move {
            let r = sent.await;
            (r.status(), axum::body::to_bytes(r.into_body(), 64 << 20).await.unwrap())
        }
    };

    // A folder larger than any body roll reads whole.
    let big: Vec<u8> = (0..6u32 << 20).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let mut t = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none()));
    let mut h = tar::Header::new_gnu();
    h.set_size(big.len() as u64);
    h.set_mode(0o644);
    t.append_data(&mut h, "big", &big[..]).unwrap();
    let packed = t.into_inner().unwrap().finish().unwrap();
    let (s, v) = bytes("PUT", format!("{base}/files?path={at}"), packed).await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&v));

    let ask = json!({ "command": "wc -c < big; mkdir out; cp big out/copy; echo \"$WHO\" >&2; exit 3", "cwd": at, "env": { "WHO": "me" }, "id": "srn_0123456789abcdef" });
    for want in [StatusCode::CREATED, StatusCode::OK] {
        let (s, v) = w.req("POST", &format!("{base}/runs"), Some(ask.clone())).await;
        assert_eq!((s, &v["id"]), (want, &ask["id"]), "asked twice, it runs once: {v}");
    }
    let (s, v) = w.req("GET", &format!("{base}/runs/srn_0123456789abcdef?until=end&wait_s=30"), None).await;
    assert_eq!((s, v["run"]["status"].as_str(), v["run"]["exit_code"].as_i64()), (StatusCode::OK, Some("exited"), Some(3)), "{v}");
    let said = |of: &str| v["output"].as_array().unwrap().iter().filter(|o| o["stream"] == of).map(|o| o["text"].as_str().unwrap()).collect::<String>();
    assert_eq!((said("stdout").trim(), said("stderr").as_str()), (big.len().to_string().as_str(), "me\n"));

    let (s, got) = bytes("GET", format!("{base}/files?path={at}/out"), Vec::new()).await;
    assert_eq!(s, StatusCode::OK);
    let mut t = tar::Archive::new(flate2::read::GzDecoder::new(&got[..]));
    let mut copy = Vec::new();
    for e in t.entries().unwrap() {
        let mut e = e.unwrap();
        if e.path().unwrap().ends_with("out/copy") {
            std::io::Read::read_to_end(&mut e, &mut copy).unwrap();
        }
    }
    assert!(copy == big, "it came back as it was made");

    // Stopped, and refused as the sandbox and roll say.
    let (_, run) = w.req("POST", &format!("{base}/runs"), Some(json!({ "command": "sleep 60", "cwd": "/" }))).await;
    let (s, v) = w.req("POST", &format!("{base}/runs/{}/stop", run["id"].as_str().unwrap()), None).await;
    assert_eq!((s, v["status"].as_str(), v["exit_code"].as_i64()), (StatusCode::OK, Some("stopped"), Some(143)), "{v}");
    let (_, v) = w.req("GET", &format!("{base}/runs"), None).await;
    assert_eq!(v["runs"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(w.req("POST", &format!("{base}/runs"), Some(json!({ "command": "true", "cwd": "/nope" }))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("POST", &format!("{base}/runs"), Some(json!({ "command": "" }))).await.0, StatusCode::BAD_REQUEST);
}

/// A sandbox whose daemon is too old to answer a stream it doesn't know says to update it, soon;
/// one that's slow to wake says to ask again, before a proxy gives up on the request.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_on_an_older_or_waking_sandbox_answers_soon() {
    let w = world(|c| c.wake_timeout = Duration::from_millis(700)).await;
    let (id, machine, token) = w.running().await;
    let runs = format!("/v1/code/agents/acme/sandboxes/{id}/runs");
    let (s, v) = w.req("POST", &runs, Some(json!({ "command": "true" }))).await;
    assert!(s == StatusCode::SERVICE_UNAVAILABLE && v["error"].as_str().unwrap().ends_with("Try again in a moment."), "{s} {v}");
    // It reads the stream's opening and says nothing, as a daemon from before 27 December 2026.
    let mut info = common::daemon::info();
    info.features.retain(|f| f != agent_proto::feature::RUNS);
    let (mut d, _) = Daemon::connect_with(&w.url, &token, info).await;
    w.wait_online(&machine, true).await;
    tokio::spawn(async move {
        loop {
            let _ = d.recv_any().await;
        }
    });
    let (s, v) = w.req("POST", &runs, Some(json!({ "command": "true" }))).await;
    assert!(s == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("roll sandbox update"), "{s} {v}");
}

/// How long a sandbox stays up unused, and when it's deleted, are its own from the start.
#[tokio::test(flavor = "multi_thread")]
async fn a_one_time_sandbox_says_when_it_sleeps_and_goes() {
    let w = world(|_| {}).await;
    let made = w.create(json!({ "name": "once", "idle_minutes": 5, "temporary": { "idle_hours": 1 } })).await;
    assert_eq!(made["sandbox"]["idle_minutes"], 5);
    let left = made["sandbox"]["expires_at"].as_i64().unwrap() - chrono::Utc::now().timestamp_millis();
    assert!((3_500_000..=3_600_000).contains(&left), "{left}");
    let kept = w.create(json!({ "name": "kept" })).await;
    assert_eq!((kept["sandbox"]["idle_minutes"].as_u64(), &kept["sandbox"]["expires_at"]), (Some(30), &Value::Null));
    for bad in [json!(0), json!(1441), json!("5")] {
        assert_eq!(w.req("POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "idle_minutes": bad }))).await.0, StatusCode::BAD_REQUEST);
    }
}

/// A page left open doesn't wake a sandbox that went to sleep; opening it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_left_open_lets_its_sandbox_sleep() {
    use axum::body::Body;
    let mut w = world(|c| c.idle_stop = Duration::from_millis(400)).await;
    w.a.router = w.a.router.clone().layer(axum::middleware::from_fn_with_state(w.a.code.clone(), code_control::agents::sandbox::ports::route));
    let made = w.create(json!({ "name": "box" })).await;
    let (id, machine) = (made["sandbox"]["id"].as_str().unwrap().to_string(), made["machine"]["id"].as_str().unwrap().to_string());
    assert_eq!(w.req("PUT", &format!("/v1/code/agents/acme/sandboxes/{id}/ports/3000"), Some(json!({ "public": true }))).await.0, StatusCode::OK);
    w.until(&id, "asleep", status_is("stopped")).await;
    let ask = |h: &[(&str, &str)]| {
        let mut r = axum::http::Request::get("/").header("host", format!("sbx-{}-3000.roll.site", machine.strip_prefix("mch_").unwrap()));
        for (k, v) in h {
            r = r.header(*k, *v);
        }
        w.a.send(r.body(Body::empty()).unwrap())
    };
    for left_open in [vec![("sec-fetch-mode", "cors"), ("sec-fetch-site", "same-origin")], vec![("sec-fetch-mode", "navigate"), ("sec-fetch-site", "same-origin")], vec![("connection", "upgrade"), ("upgrade", "websocket")]] {
        assert_eq!(ask(&left_open).await.status(), StatusCode::SERVICE_UNAVAILABLE, "{left_open:?}");
    }
    assert_eq!(w.sandbox(&id).await.unwrap()["desired"], "asleep");
    let opened = ask(&[("sec-fetch-mode", "navigate"), ("sec-fetch-site", "none"), ("sec-fetch-user", "?1")]);
    tokio::select! {
        r = opened => panic!("answered with no daemon: {}", r.status()),
        _ = w.until(&id, "woken", |s| s["desired"] == "running") => {}
    }
}

/// A thread that says it runs and shows nothing for long no longer keeps its sandbox up, and its
/// owner is told; one whose agent still says things does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_threads_sandbox_sleeps_and_its_owner_is_told() {
    let w = world(|c| (c.idle_stop, c.stuck_stop) = (IDLE, IDLE * 2)).await;
    let (id, _, token) = w.running().await;
    let (mut d, _) = Daemon::connect(&w.url, &token).await;
    d.upsert(vec![Stamped { seq: 1, entity: thread_record("thr_1", "running") }]).await;
    let using = |cpu| DaemonFrame::Usage { usage: agent_proto::MachineUsage { cpu, memory: None, disk: None, cleared: None, ports: Vec::new(), runs: 0 } };
    for _ in 0..16 {
        d.send(&using(40)).await;
        tokio::time::sleep(IDLE / 4).await;
    }
    assert_eq!(w.sandbox(&id).await.unwrap()["status"], "running", "up while it works");
    let mut usage = tokio::time::interval(IDLE / 4);
    let asleep = w.until(&id, "asleep", |s| s["stopped_reason"] == "idle");
    tokio::pin!(asleep);
    loop {
        tokio::select! {
            _ = &mut asleep => break,
            _ = usage.tick() => {
                d.try_send(&using(1)).await;
            }
        }
    }
    let (_, notices) = w.req("GET", "/v1/code/agents/acme/automations/notices", None).await;
    assert_eq!(notices[0]["title"], "box went to sleep with a thread that wasn't done", "{notices}");
}

/// The sandbox's runs service, answering every command with `out` as it is then: its port, and how
/// many commands it was asked to run.
async fn answers(out: Arc<parking_lot::Mutex<&'static str>>) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    use axum::routing::{get, post};
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let run = |status: &str| json!({ "id": "srn_0123456789abcdef", "command": "look", "cwd": "/", "status": status, "exit_code": 0, "timeout_s": 120, "started_at": 1 });
    let (n, started, ended) = (asked.clone(), run("running"), run("exited"));
    let app = axum::Router::new()
        .route("/runs", post(move || async move { n.fetch_add(1, std::sync::atomic::Ordering::SeqCst); axum::Json(started) }))
        .route("/runs/{id}", get(move || async move { axum::Json(json!({ "run": ended, "output": [{ "stream": "stdout", "text": *out.lock() }], "next": 1 })) }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, asked)
}

/// A sandbox past its end is looked at first: woken for it and stopped again, kept while it has
/// work that isn't pushed (looked at once, its owner told), deleted once it has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_temporary_sandbox_with_work_that_isnt_pushed_stays() {
    let w = world(|_| {}).await;
    w.a.code.set_expiry_every(Duration::from_millis(50));
    let (id, machine, token) = w.running().await;
    let out = Arc::new(parking_lot::Mutex::new("web\t2\t1\t0\nroll:done\n"));
    let (service, asked) = answers(out.clone()).await;
    let (d, _) = Daemon::connect(&w.url, &token).await;
    let link = tokio::spawn(opens_ports(d, service));
    w.wait_online(&machine, true).await;
    w.req("POST", &format!("/v1/code/agents/acme/sandboxes/{id}/stop"), None).await;
    w.until(&id, "stopped", status_is("stopped")).await;
    link.abort();
    w.wait_online(&machine, false).await;

    let path = format!("/v1/code/agents/acme/machines/{machine}");
    let ends = |ms: i64| json!({ "temporary": { "at": code_sql::now_ms() + ms } });
    let (s, v) = w.req("PATCH", &path, Some(ends(300))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    w.until(&id, "woken for a look", |s| s["desired"] == "running").await;
    w.instance_is(&id, "running").await;
    let (d, _) = Daemon::connect(&w.url, &token).await;
    let link = tokio::spawn(opens_ports(d, service));
    let s = w.until(&id, "stopped again", |s| s["status"] == "stopped" && s["desired"] == "stopped").await;
    assert_eq!(s["stopped_reason"], "owner", "{s}");
    link.abort();
    let deadline = Instant::now() + Duration::from_secs(10);
    let waiting = loop {
        let m = w.machine(&machine).await.expect("it stays");
        if let Some(why) = m["temporary"]["waiting"].as_str() {
            break why.to_string();
        }
        assert!(Instant::now() < deadline, "never waited: {m}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert_eq!(waiting, "it has work that isn't pushed: web (2 changed files, 1 commit)");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1, "looked at once");
    assert_eq!(w.sandbox(&id).await.unwrap()["status"], "stopped");
    let (_, notices) = w.req("GET", "/v1/code/agents/acme/automations/notices", None).await;
    assert!(notices.as_array().unwrap().iter().any(|n| n["title"] == "box is past its lifetime" && n["body"].as_str().unwrap().contains("web (2 changed files, 1 commit)")), "{notices}");

    // Pushed, and past another end.
    *out.lock() = "roll:done\n";
    w.wait_online(&machine, false).await;
    assert_eq!(w.req("PATCH", &path, Some(ends(300))).await.0, StatusCode::OK);
    w.until(&id, "woken again", |s| s["desired"] == "running").await;
    w.instance_is(&id, "running").await;
    let (d, _) = Daemon::connect(&w.url, &token).await;
    tokio::spawn(opens_ports(d, service));
    w.until(&id, "deleted", |s| s.is_null() || s["status"] == "deleting").await;
}

/// One that goes when it's idle stays while something runs there, however long, and is deleted, not
/// put to sleep, once nothing does; with work that isn't pushed it sleeps instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_temporary_sandbox_is_deleted_once_its_idle() {
    let w = world(|c| c.minute = IDLE).await;
    w.a.code.set_expiry_every(Duration::from_millis(50));
    for (left, stays) in [("roll:done\n", false), ("web\t1\t0\t0\nroll:done\n", true)] {
        let made = w.create(json!({ "name": "sitting", "temporary": { "idle_minutes": 1 } })).await;
        let (id, machine) = (made["sandbox"]["id"].as_str().unwrap().to_string(), made["machine"]["id"].as_str().unwrap().to_string());
        assert_eq!(made["machine"]["temporary"]["lifetime"], json!({ "idle_minutes": 1 }));
        w.until(&id, "running", status_is("running")).await;
        let token = w.mock.lock().creates.iter().find(|c| c["metadata"]["roll_sandbox"] == id.as_str()).unwrap()["env"]["ROLL_AGENT_TOKEN"].as_str().unwrap().to_string();
        let (mut d, _) = Daemon::connect(&w.url, &token).await;
        // A command that outlasts its idle time.
        let using = |runs| DaemonFrame::Usage { usage: agent_proto::MachineUsage { cpu: 1, memory: None, disk: None, cleared: None, ports: Vec::new(), runs } };
        for _ in 0..12 {
            d.send(&using(1)).await;
            tokio::time::sleep(IDLE / 4).await;
        }
        assert_eq!(w.sandbox(&id).await.unwrap()["desired"], "running", "up while a command runs");
        // Asleep, and up again at once for the look at what's on it.
        let mid = w.mock.lock().of(&id).0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.mock.lock().asked(&mid, "sleep").is_empty() {
            assert!(Instant::now() < deadline, "never went to sleep");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        drop(d);
        w.instance_is(&id, "running").await;
        // It stays up for that, however long it takes to connect.
        tokio::time::sleep(IDLE * 2).await;
        assert_eq!((w.instance(&id).as_str(), w.mock.lock().asked(&mid, "sleep").len()), ("running", 1));
        let (service, _) = answers(Arc::new(parking_lot::Mutex::new(left))).await;
        let (d, _) = Daemon::connect(&w.url, &token).await;
        let link = tokio::spawn(opens_ports(d, service));
        if stays {
            w.until(&id, "asleep with work on it", |s| s["status"] == "stopped" && s["desired"] == "asleep").await;
            let deadline = Instant::now() + Duration::from_secs(5);
            while w.machine(&machine).await.unwrap()["temporary"]["waiting"] != "it has work that isn't pushed: web (1 changed file)" {
                assert!(Instant::now() < deadline, "never waited");
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        } else {
            w.until(&id, "deleted", |s| s.is_null() || s["status"] == "deleting").await;
        }
        link.abort();
    }
    // roll can't tell when a person's own machine is idle.
    let (_, v) = w.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "studio" }))).await;
    let studio = v["machine"]["id"].as_str().unwrap();
    for (what, want) in [(json!({ "idle_minutes": 30 }), StatusCode::BAD_REQUEST), (json!({ "idle_hours": 1 }), StatusCode::OK)] {
        assert_eq!(w.req("PATCH", &format!("/v1/code/agents/acme/machines/{studio}"), Some(json!({ "temporary": what }))).await.0, want);
    }
}
