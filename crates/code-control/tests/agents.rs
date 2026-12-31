//! The agents relay (`src/agents/`, docs/code/agents.md): device login, machines, the daemon's
//! WebSocket (a test daemon speaking the real protocol over a real socket), the mirror behind
//! `/state` and `/events`, and commands.

mod common;

use agent_proto::{Command, DaemonFrame, Entity, MachineConfig, MachineInfo, ProviderId, RelayFrame, Reply, SettingsBase, Stamped, StreamEvent};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::daemon::{Daemon, dial, info};
use common::{App, app};
use futures::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;

const ADMIN: &str = "admin-secret";

/// `acme` with an owner token, an agent token and another owner's token.
struct World {
    a: App,
    url: String,
    owner: String,
    agent: String,
    other: String,
}

async fn world() -> World {
    let a = app(Some(ADMIN));
    for o in ["acme", "other"] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": o, "kind": "org" })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let mint = |owner: &'static str, name: &'static str| {
        let a = &a;
        async move {
            let (s, t) = a.req("POST", &format!("/v1/code/owners/{owner}/tokens"), Some(json!({ "name": name })), Some(ADMIN)).await;
            assert_eq!(s, StatusCode::CREATED);
            t["token"].as_str().unwrap().to_string()
        }
    };
    let owner = mint("acme", "me").await;
    a.bot("acme", "bot", &[], Some(ADMIN)).await;
    let agent = mint("acme", "agent:bot").await;
    let other = mint("other", "me").await;
    let url = a.serve().await;
    World { a, url, owner, agent, other }
}

impl World {
    async fn req(&self, method: &str, path: &str, body: Option<Value>, who: &str) -> (StatusCode, Value) {
        self.a.req(method, path, body, Some(who)).await
    }

    /// A machine added from the dashboard: (id, its token).
    async fn machine(&self, name: &str) -> (String, String) {
        let (s, v) = self.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": name })), &self.owner).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        (v["machine"]["id"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string())
    }
}

fn entity(v: Value) -> Entity {
    serde_json::from_value(v).unwrap()
}

fn project(id: &str, name: &str) -> Entity {
    entity(json!({ "kind": "project", "id": id, "name": name, "path": "/src/x", "created_at": 1, "updated_at": 1 }))
}

fn thread(id: &str, title: &str) -> Entity {
    entity(json!({
        "kind": "thread", "id": id, "project": "prj_1", "title": title, "provider": "codex", "model": null,
        "runtime_mode": "full_access", "interaction_mode": "default", "cwd": "/src/x", "status": "idle",
        "run_count": 0, "pending_requests": 0, "created_at": 1, "updated_at": 1
    }))
}

fn node(id: &str, thread: &str, text: &str) -> Entity {
    entity(json!({
        "kind": "node", "id": id, "thread": thread, "run": "run_1", "ordinal": 1, "status": "completed",
        "started_at": 1, "body": { "type": "message", "text": text }
    }))
}

fn stamped(seq: u64, entity: Entity) -> Stamped {
    Stamped { seq, entity }
}

/// An SSE stream read from the router.
struct Events {
    body: axum::body::BodyDataStream,
    buf: String,
}

#[derive(Debug)]
struct Sse {
    id: Option<u64>,
    event: String,
    data: StreamEvent,
}

impl Events {
    async fn open(a: &App, path: &str, who: &str, last: Option<u64>) -> Events {
        let mut b = Request::get(path).header("authorization", format!("Bearer {who}"));
        if let Some(l) = last {
            b = b.header("last-event-id", l.to_string());
        }
        let resp = a.send(b.body(Body::empty()).unwrap()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body().into_data_stream();
        // The stream says something at once (WebKit waits for the first bytes before it's open).
        let first = tokio::time::timeout(Duration::from_secs(2), body.next()).await.expect("bytes at once").expect("stream open").unwrap();
        let buf = String::from_utf8_lossy(&first).into_owned();
        assert!(buf.starts_with(':'), "{buf:?}");
        Events { body, buf }
    }

    async fn next(&mut self) -> Sse {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..end + 2).collect();
                let (mut id, mut event, mut data) = (None, String::new(), None);
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("id:") {
                        id = Some(v.trim().parse().unwrap());
                    } else if let Some(v) = line.strip_prefix("event:") {
                        event = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data = Some(serde_json::from_str(v.trim()).unwrap());
                    }
                }
                // Keep-alive comments have no data.
                if let Some(data) = data {
                    return Sse { id, event, data };
                }
                continue;
            }
            let chunk = tokio::time::timeout(Duration::from_secs(10), self.body.next()).await.expect("an event within 10 s").expect("stream open").unwrap();
            self.buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    /// The next entity event.
    async fn entity(&mut self) -> (u64, Entity) {
        loop {
            let e = self.next().await;
            if let StreamEvent::Entity(m) = e.data {
                assert_eq!((e.event.as_str(), e.id), ("entity", Some(m.cursor)));
                return (m.cursor, m.entity);
            }
        }
    }

    /// No event within `ms` (keep-alives aside).
    async fn quiet(&mut self, ms: u64) {
        if let Ok(e) = tokio::time::timeout(Duration::from_millis(ms), self.next()).await {
            panic!("expected nothing, got {e:?}");
        }
    }
}

async fn wait_online(w: &World, machine: &str, online: bool) {
    for _ in 0..200 {
        let (_, v) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
        if v.as_array().unwrap().iter().any(|m| m["id"] == machine && m["online"] == online) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{machine} never became online={online}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_login_hands_out_a_machine_token_once() {
    let w = world().await;
    let (s, login) = w.a.req("POST", "/v1/code/agents/login", Some(json!({ "name": "laptop", "hostname": "ada-mbp.local\n", "os": "macos" })), None).await;
    assert_eq!(s, StatusCode::OK, "{login}");
    let user_code = login["user_code"].as_str().unwrap().to_string();
    let device = json!({ "device_code": login["device_code"] });
    assert_eq!(login["verification_uri"], format!("https://roll.sh/dashboard/agents/connect?code={user_code}"));
    assert_eq!((login["interval"].as_u64(), login["expires_in"].as_u64()), (Some(5), Some(900)));

    let (_, p) = w.a.req("POST", "/v1/code/agents/login/poll", Some(device.clone()), None).await;
    assert_eq!(p["status"], "pending");
    // The approver sees which machine asks (the code typed any way: lowercase, without the dash).
    let pending = format!("/v1/code/agents/acme/login/{}", user_code.to_lowercase().replace('-', ""));
    let (s, asks) = w.req("GET", &pending, None, &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{asks}");
    let asks: agent_proto::PendingLogin = serde_json::from_value(asks).unwrap();
    assert_eq!((asks.user_code.as_str(), asks.name.as_str(), asks.hostname.as_deref(), asks.os.as_deref()), (user_code.as_str(), "laptop", Some("ada-mbp.local"), Some("macos")));
    // Only the owner approves: not its agents, not another owner, not anonymous.
    let body = json!({ "user_code": user_code.to_lowercase().replace('-', "") });
    for (who, want) in [(Some(w.agent.as_str()), StatusCode::FORBIDDEN), (Some(w.other.as_str()), StatusCode::FORBIDDEN), (None, StatusCode::UNAUTHORIZED)] {
        assert_eq!(w.a.req("POST", "/v1/code/agents/acme/login/approve", Some(body.clone()), who).await.0, want);
    }
    let (s, _) = w.req("POST", "/v1/code/agents/acme/login/approve", Some(json!({ "user_code": user_code, "name": "work laptop" })), &w.owner).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Approving twice: the login isn't pending any more.
    assert_eq!(w.req("POST", "/v1/code/agents/acme/login/approve", Some(json!({ "user_code": user_code })), &w.owner).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("GET", &pending, None, &w.owner).await.0, StatusCode::NOT_FOUND);

    let (_, p) = w.a.req("POST", "/v1/code/agents/login/poll", Some(device.clone()), None).await;
    assert_eq!((p["status"].as_str(), p["owner"].as_str()), (Some("approved"), Some("acme")), "{p}");
    let minted = p["token"].as_str().unwrap().to_string();
    assert!(minted.starts_with("rlm_"));
    let machine = p["machine"].as_str().unwrap().to_string();
    // Once.
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(device), None).await.1["status"], "expired");

    let (_, list) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    assert_eq!(list[0]["id"], machine.as_str());
    assert_eq!((list[0]["name"].as_str(), list[0]["online"].as_bool()), (Some("work laptop"), Some(false)));
    // The token opens the link and nothing else.
    let (d, resume_from) = Daemon::connect(&w.url, &minted).await;
    assert_eq!(resume_from, 0);
    drop(d);
    assert_eq!(w.req("GET", "/v1/code/agents/acme/machines", None, &minted).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(w.req("GET", "/v1/code/repos", None, &minted).await.0, StatusCode::UNAUTHORIZED);

    // A denied login never gets a token; unknown ones are expired.
    let (_, login) = w.a.req("POST", "/v1/code/agents/login", None, None).await;
    let device = json!({ "device_code": login["device_code"] });
    let (s, _) = w.req("POST", "/v1/code/agents/acme/login/deny", Some(json!({ "user_code": login["user_code"] })), &w.owner).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(device.clone()), None).await.1["status"], "denied");
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(device), None).await.1["status"], "expired");
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(json!({ "device_code": "rld_nope" })), None).await.1["status"], "expired");
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(json!({})), None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(w.req("POST", "/v1/code/agents/acme/login/approve", Some(json!({ "user_code": "BCDF-GHJK" })), &w.owner).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("POST", "/v1/code/agents/acme/login/approve", Some(json!({})), &w.owner).await.0, StatusCode::BAD_REQUEST);
    let (_, list) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "only the approved one: {list}");
}

/// "Connect your computer": the owner makes a one-use install code for a machine id chosen then;
/// the machine exchanges it once (no caller) for that machine of that owner and its token, named as
/// it says. A used, expired or unknown code is `expired`; only the owner makes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_install_code_is_exchanged_once_for_its_machine() {
    let w = world().await;
    for (who, want) in [(Some(w.agent.as_str()), StatusCode::FORBIDDEN), (Some(w.other.as_str()), StatusCode::FORBIDDEN), (None, StatusCode::UNAUTHORIZED)] {
        assert_eq!(w.a.req("POST", "/v1/code/agents/acme/install-codes", None, who).await.0, want);
    }
    let (s, made) = w.req("POST", "/v1/code/agents/acme/install-codes", None, &w.owner).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let code = made["code"].as_str().unwrap().to_string();
    let machine = made["machine"].as_str().unwrap().to_string();
    assert!(code.starts_with("rli_") && machine.starts_with("mch_"), "{made}");
    assert_eq!(made["expires_in"].as_u64(), Some(900));
    // Not a machine yet, and not a login anyone approves again.
    let (_, list) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    assert_eq!(list.as_array().unwrap().len(), 0, "{list}");

    let exchange = json!({ "device_code": code, "name": "ada-mbp" });
    let (s, p) = w.a.req("POST", "/v1/code/agents/login/poll", Some(exchange.clone()), None).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!((p["status"].as_str(), p["owner"].as_str(), p["machine"].as_str()), (Some("approved"), Some("acme"), Some(machine.as_str())), "{p}");
    let token = p["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("rlm_"));
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(exchange), None).await.1["status"], "expired", "once");
    let (_, list) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    assert_eq!((list[0]["id"].as_str(), list[0]["name"].as_str()), (Some(machine.as_str()), Some("ada-mbp")), "{list}");
    let (d, _) = Daemon::connect(&w.url, &token).await;
    drop(d);

    // Past its 15 minutes it's gone, approved or not.
    let (_, made) = w.req("POST", "/v1/code/agents/acme/install-codes", None, &w.owner).await;
    let db = w.a.code.db.sql();
    db.execute("UPDATE agent_logins SET expires_at = ? WHERE machine_id = ?", code_sql::params![code_sql::now_ms() - 1, made["machine"].as_str().unwrap()]).unwrap();
    assert_eq!(w.a.req("POST", "/v1/code/agents/login/poll", Some(json!({ "device_code": made["code"] })), None).await.1["status"], "expired");
    let (_, list) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
}

/// `POST /v1/code/agents/login` from a client address (as `rolld` serves it, with ConnectInfo).
async fn login_from(w: &World, addr: &str) -> (StatusCode, Value) {
    let mut req = Request::post("/v1/code/agents/login").header("content-type", "application/json").body(Body::from(json!({ "name": "m" }).to_string())).unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(addr.parse::<std::net::SocketAddr>().unwrap()));
    let r = w.a.send(req).await;
    let status = r.status();
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// Anyone may start a login, so pending logins are capped per client address (an IPv6 /64 is
/// one client) and a full table makes room from the noisiest client instead of refusing
/// everyone: one client (or many) can't lock the others out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logins_are_capped_per_client_and_a_full_table_never_locks_others_out() {
    use code_control::agents::store::{self, LoginCaps, LoginMachine, MAX_PENDING_PER_CLIENT, NewLogin};
    let w = world().await;
    for i in 0..MAX_PENDING_PER_CLIENT {
        let (s, v) = login_from(&w, &format!("10.9.0.1:{}", 1000 + i)).await;
        assert_eq!(s, StatusCode::OK, "{i}: {v}");
    }
    let (s, v) = login_from(&w, "10.9.0.1:9").await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert!(v["error"].as_str().unwrap().contains("from this address"), "{v}");
    assert_eq!(login_from(&w, "10.9.0.2:9").await.0, StatusCode::OK, "another address");
    for i in 0..MAX_PENDING_PER_CLIENT {
        assert_eq!(login_from(&w, &format!("[2001:db8::{:x}]:1", i + 1)).await.0, StatusCode::OK);
    }
    assert_eq!(login_from(&w, "[2001:db8::ffff]:1").await.0, StatusCode::TOO_MANY_REQUESTS, "the same /64");
    assert_eq!(login_from(&w, "[2001:db8:0:1::1]:1").await.0, StatusCode::OK, "another /64");

    // A full table: the oldest login of the client with the most waiting goes.
    let db = w.a.code.db.sql();
    db.execute("DELETE FROM agent_logins", ()).unwrap();
    let caps = LoginCaps { per_client: 5, total: 6 };
    let m = LoginMachine { name: "m", hostname: None, os: None };
    let add = |n: &str, client: &str| store::create_login(db, &format!("hash-{n}"), &format!("CODE-{n}"), &m, client, caps).unwrap();
    for n in ["A1", "A2", "A3", "A4"] {
        assert!(matches!(add(n, "ip:a"), NewLogin::Created));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(matches!(add("B1", "ip:b"), NewLogin::Created));
    assert!(matches!(add("A5", "ip:a"), NewLogin::Created));
    assert!(matches!(add("A6", "ip:a"), NewLogin::Busy), "a's own cap");
    assert!(matches!(add("C1", "ip:c"), NewLogin::Created), "full, and still not refused");
    let left = |code: &str| store::pending_login(db, code).unwrap().is_some();
    assert!(!left("CODE-A1") && left("CODE-A2") && left("CODE-B1") && left("CODE-C1"));
    assert!(matches!(add("D1", "ip:d"), NewLogin::Created));
    assert!(!left("CODE-A2") && left("CODE-B1") && left("CODE-C1") && left("CODE-D1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machines_are_managed_by_the_owner_and_revoking_closes_the_link() {
    let w = world().await;
    let (id, minted) = w.machine("box").await;
    // Agents read and drive, but don't manage.
    assert_eq!(w.req("GET", "/v1/code/agents/acme/machines", None, &w.agent).await.0, StatusCode::OK);
    for (m, p) in [("POST", "/v1/code/agents/acme/machines".to_string()), ("PATCH", format!("/v1/code/agents/acme/machines/{id}")), ("DELETE", format!("/v1/code/agents/acme/machines/{id}"))] {
        assert_eq!(w.req(m, &p, Some(json!({ "name": "x" })), &w.agent).await.0, StatusCode::FORBIDDEN, "{m} {p}");
        assert_eq!(w.req(m, &p, Some(json!({ "name": "x" })), &w.other).await.0, StatusCode::FORBIDDEN, "{m} {p}");
    }
    assert_eq!(w.req("GET", "/v1/code/agents/acme/machines", None, &w.other).await.0, StatusCode::NOT_FOUND);
    let (s, m) = w.req("PATCH", &format!("/v1/code/agents/acme/machines/{id}"), Some(json!({ "name": "  build box \n" })), &w.owner).await;
    assert_eq!((s, m["name"].as_str()), (StatusCode::OK, Some("build box")));
    assert_eq!(w.req("PATCH", &format!("/v1/code/agents/acme/machines/{id}"), Some(json!({ "name": "" })), &w.owner).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(w.req("PATCH", "/v1/code/agents/acme/machines/mch_nope", Some(json!({ "name": "x" })), &w.owner).await.0, StatusCode::NOT_FOUND);
    // The colour and kind the owner picks; one key at a time, `null` clears, unknown ones refused.
    let (s, m) = w.req("PATCH", &format!("/v1/code/agents/acme/machines/{id}"), Some(json!({ "color": "teal", "kind": "laptop" })), &w.owner).await;
    assert_eq!((s, m["name"].as_str(), &m["appearance"]), (StatusCode::OK, Some("build box"), &json!({ "color": "teal", "kind": "laptop" })));
    let (_, m) = w.req("PATCH", &format!("/v1/code/agents/acme/machines/{id}"), Some(json!({ "kind": null })), &w.owner).await;
    assert_eq!(m["appearance"], json!({ "color": "teal" }));
    for bad in [json!({ "color": "orange" }), json!({ "kind": "toaster" }), json!({})] {
        assert_eq!(w.req("PATCH", &format!("/v1/code/agents/acme/machines/{id}"), Some(bad.clone()), &w.owner).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }

    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    wait_online(&w, &id, true).await;
    let mut ev = Events::open(&w.a, "/v1/code/agents/acme/events", &w.owner, None).await;
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/machines/{id}"), None, &w.owner).await.0, StatusCode::NO_CONTENT);
    // The link closes at once, saying the token is revoked.
    assert_eq!(d.recv_or_close().await.unwrap_err(), Some(4401));
    let e = ev.next().await;
    assert!(matches!(&e.data, StreamEvent::MachineRemoved { machine, .. } if machine.as_str() == id), "{e:?}");
    assert_eq!(e.event, "machine_removed");
    // The token is dead, and the machine gone.
    let err = dial(&w.url, &minted).await.err().expect("refused");
    assert!(err.to_string().contains("401"), "{err}");
    assert_eq!(w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await.1, json!([]));
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/machines/{id}"), None, &w.owner).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_link_refuses_other_tokens_and_protocols() {
    let w = world().await;
    let (_, minted) = w.machine("box").await;
    for bad in [w.owner.as_str(), "rlm_nope", ADMIN] {
        let err = dial(&w.url, bad).await.err().expect("refused");
        assert!(err.to_string().contains("401"), "{bad}: {err}");
    }
    // A plain GET (no upgrade) says which machine the token is (`roll agent login --machine-token`).
    let (s, v) = w.a.req("GET", "/v1/code/agents/connect", None, Some(&minted)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let who: agent_proto::MachineLogin = serde_json::from_value(v).unwrap();
    assert_eq!((who.owner.as_str(), who.machine.name.as_str(), who.machine.online), ("acme", "box", false));
    // Another protocol version.
    let mut d = dial(&w.url, &minted).await.unwrap();
    d.send(&DaemonFrame::Hello { protocol: agent_proto::PROTOCOL + 1, info: info() }).await;
    assert_eq!(d.recv_or_close().await.unwrap_err(), Some(4400));
    // Something other than hello first.
    let mut d = dial(&w.url, &minted).await.unwrap();
    d.send(&DaemonFrame::Pong).await;
    assert_eq!(d.recv_or_close().await.unwrap_err(), Some(4400));
    // A newer link replaces the older one.
    let (mut first, _) = Daemon::connect(&w.url, &minted).await;
    let (mut second, _) = Daemon::connect(&w.url, &minted).await;
    assert_eq!(first.recv_or_close().await.unwrap_err(), Some(4409));

    // A machine revokes itself (`roll agent logout`): only with its own machine token.
    let (_, other_token) = w.machine("other").await;
    for bad in [w.owner.as_str(), "rlm_nope"] {
        assert_eq!(w.a.req("DELETE", "/v1/code/agents/connect", None, Some(bad)).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(w.a.req("DELETE", "/v1/code/agents/connect", None, Some(&minted)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(second.recv_or_close().await.unwrap_err(), Some(4401));
    assert_eq!(w.a.req("DELETE", "/v1/code/agents/connect", None, Some(&minted)).await.0, StatusCode::UNAUTHORIZED);
    let (_, list) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    assert_eq!(list.as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect::<Vec<_>>(), ["other"], "{list}");
    Daemon::connect(&w.url, &other_token).await;
}

/// After `hello`, a daemon frame the relay can't read costs only itself: it's skipped, a
/// reply's waiters get an error at once (not the timeout), an entities batch keeps the records
/// that do parse, and the link stays up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_daemon_frames_are_skipped_not_the_link() {
    let w = std::sync::Arc::new(world().await);
    let (id, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    d.send_text("not json").await;
    d.send_text(r#"{"type":"from_the_future","x":1}"#).await;
    d.send_binary(b"\x00\x01").await;
    let good = serde_json::to_value(stamped(1, project("prj_1", "api"))).unwrap();
    let future = json!({ "seq": 2, "entity": { "kind": "hologram", "id": "hol_1" } });
    d.send_text(&json!({ "type": "entities", "items": [good, future] }).to_string()).await;
    assert_eq!(d.recv().await, Some(RelayFrame::Ack { seq: 1 }), "the records that parse are kept");

    let path = format!("/v1/code/agents/acme/machines/{id}/commands");
    let cmd = |cid: &str| json!({ "id": cid, "command": { "type": "run.interrupt", "thread": "thr_a" } });
    w.a.code.agents.set_command_timeout(Duration::from_secs(20));
    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), cmd("c1"));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    assert!(matches!(d.recv().await, Some(RelayFrame::Command { id, .. }) if id == "c1"));
    let started = std::time::Instant::now();
    d.send_text(r#"{"type":"reply","id":"c1","result":{"type":"from_the_future"}}"#).await;
    let (s, r) = pending.await.unwrap();
    assert_eq!((s, r["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("internal")), "{r}");
    assert!(started.elapsed() < Duration::from_secs(5), "answered at once, not at the timeout");

    // Still the machine's link: commands go and come back.
    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), cmd("c2"));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    assert!(matches!(d.recv().await, Some(RelayFrame::Command { id, .. }) if id == "c2"));
    d.send(&DaemonFrame::Reply { id: "c2".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    assert_eq!(state["machines"][0]["online"], true, "{state}");
    assert!(state["entities"].as_array().unwrap().iter().any(|m| m["entity"]["id"] == "prj_1"), "{state}");
}

/// A machine's mirror is bounded: past its quota of records or size, new and growing records
/// aren't kept (updates that don't grow and tombstones are), the batch is still acked, and the
/// daemon gets a notice saying so. The counts survive a reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mirror_keeps_a_machine_within_its_quota() {
    let w = world().await;
    w.a.code.agents.set_quota(code_control::agents::store::Quota { records: 3, size: 2_000, owner_size: 1 << 20 });
    let (_, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    let ids = |state: &Value| -> Vec<String> {
        let mut v: Vec<String> = state["entities"].as_array().unwrap().iter().map(|m| m["entity"]["id"].as_str().unwrap().to_string()).collect();
        v.sort();
        v
    };
    assert_eq!(d.upsert(vec![stamped(1, project("prj_1", "a")), stamped(2, project("prj_2", "b")), stamped(3, project("prj_3", "c"))]).await, 3);
    assert_eq!(d.upsert(vec![stamped(4, project("prj_4", "d"))]).await, 4, "acked, though not kept");
    match d.recv().await {
        Some(RelayFrame::Notice { message }) => assert!(message.contains("didn't keep 1 of this machine's records"), "{message}"),
        other => panic!("expected a notice, got {other:?}"),
    }
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    assert_eq!(ids(&state), ["prj_1", "prj_2", "prj_3"]);
    // Updates that don't grow are kept; a tombstone too, and it frees nothing it didn't hold.
    let removed = entity(json!({ "kind": "removed", "entity": "project", "id": "prj_2" }));
    assert_eq!(d.upsert(vec![stamped(5, project("prj_1", "z")), stamped(6, removed)]).await, 6);
    // Size: a record that grows past it isn't kept (no second notice within the minute).
    assert_eq!(d.upsert(vec![stamped(7, project("prj_3", &"x".repeat(3_000)))]).await, 7);
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    assert_eq!(ids(&state), ["prj_1", "prj_3"]);
    let names: Vec<&str> = state["entities"].as_array().unwrap().iter().map(|m| m["entity"]["name"].as_str().unwrap()).collect();
    assert_eq!(names.iter().filter(|n| n.len() > 100).count(), 0, "{names:?}");
    assert!(names.contains(&"z"), "{names:?}");
    // Reconnected, the counts come from the records again: still full.
    drop(d);
    let (mut d, resume) = Daemon::connect(&w.url, &minted).await;
    assert_eq!(resume, 7);
    assert_eq!(d.upsert(vec![stamped(8, project("prj_5", "e"))]).await, 8);
    assert!(matches!(d.recv().await, Some(RelayFrame::Notice { .. })), "a new link says so again");
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    assert_eq!(ids(&state), ["prj_1", "prj_3"]);
}

/// The mirror keeps the end of a step's output from 30 days ago; a newer one, and what was said, stay
/// whole, and the machine isn't asked for anything again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_step_output_is_cut_to_its_end() {
    let w = world().await;
    let (machine, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    let now = code_sql::now_ms();
    let output = format!("START{}é the end", "é".repeat(20_000));
    let step = |id: &str, completed: i64| {
        entity(json!({
            "kind": "node", "id": id, "thread": "thr_a", "run": "run_1", "ordinal": 1, "status": "completed",
            "started_at": 1, "completed_at": completed,
            "body": { "type": "tool", "name": "Bash", "kind": "command", "title": "cargo test", "input": { "command": "cargo test" }, "output": output, "exit_code": 0 }
        }))
    };
    let day = 86_400_000;
    let said = node("nod_said", "thr_a", &"word ".repeat(4_000));
    d.upsert(vec![stamped(1, thread("thr_a", "a")), stamped(2, step("nod_old", now - 31 * day)), stamped(3, step("nod_new", now - 29 * day)), stamped(4, said.clone())]).await;
    let db = w.a.code.db.sql();
    let size = || db.query_row("SELECT size FROM agent_machines WHERE id = ?", [&machine], |r| r.get::<_, i64>(0)).unwrap();
    let before = size();
    // As rows from before the column are.
    db.execute("UPDATE agent_entities SET cut_at = 0", ()).unwrap();
    assert!(!code_control::agents::store::cut_old_output(db, now).unwrap());

    let (_, state) = w.req("GET", "/v1/code/agents/acme/state?threads=thr_a", None, &w.owner).await;
    let held = |id: &str| state["entities"].as_array().unwrap().iter().find(|m| m["entity"]["id"] == id).unwrap()["entity"].clone();
    let cut = held("nod_old")["body"]["output"].as_str().unwrap().to_string();
    assert!(cut.ends_with("é the end") && !cut.contains("START") && cut.chars().count() < 2_100, "{} characters", cut.chars().count());
    assert_eq!(held("nod_old")["body"]["exit_code"], 0);
    assert_eq!(held("nod_new")["body"]["output"], output);
    assert_eq!(serde_json::from_value::<Entity>(held("nod_said")).unwrap(), said);
    let after = size();
    assert!(before - after > 17_000, "{before}, then {after}");

    // The newer one's turn comes; what's cut isn't cut again.
    code_control::agents::store::cut_old_output(db, now + 2 * day).unwrap();
    assert!(size() < after - 17_000);
    let left: i64 = db.query_row("SELECT COUNT(*) FROM agent_entities WHERE kind = 'node' AND cut_at IS NOT NULL", (), |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
    drop(d);
    let (_, resume) = Daemon::connect(&w.url, &minted).await;
    assert_eq!(resume, 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_are_mirrored_into_state_and_events() {
    let w = world().await;
    let (id, minted) = w.machine("box").await;
    let mut ev = Events::open(&w.a, "/v1/code/agents/acme/events?threads=thr_a", &w.agent, None).await;
    let (mut d, from) = Daemon::connect(&w.url, &minted).await;
    assert_eq!(from, 0);
    // The machine came online.
    let e = ev.next().await;
    let StreamEvent::Machine { machine, cursor } = &e.data else { panic!("{e:?}") };
    assert_eq!((machine.id.as_str(), machine.online, e.id), (id.as_str(), true, Some(*cursor)));
    assert_eq!(machine.info.as_ref().unwrap().hostname, "box");

    let acked = d
        .upsert(vec![stamped(1, project("prj_1", "x")), stamped(2, thread("thr_a", "a")), stamped(3, thread("thr_b", "b")), stamped(4, node("nod_1", "thr_a", "hi")), stamped(5, node("nod_2", "thr_b", "yo"))])
        .await;
    assert_eq!(acked, 5);
    // Shell records, and detail only for the thread asked for.
    let mut got = Vec::new();
    for _ in 0..4 {
        got.push(ev.entity().await.1.id().to_string());
    }
    assert_eq!(got, ["prj_1", "thr_a", "thr_b", "nod_1"]);
    ev.quiet(200).await;

    // An older seq of a record changes nothing; a newer one replaces it.
    assert_eq!(d.upsert(vec![stamped(2, thread("thr_a", "stale"))]).await, 2);
    assert_eq!(d.upsert(vec![stamped(6, thread("thr_a", "renamed"))]).await, 6);
    let (_, e) = ev.entity().await;
    assert!(matches!(&e, Entity::Thread(t) if t.title == "renamed"));

    // Deltas: for the threads asked for, without an id.
    let delta = agent_proto::Delta::Text { thread: agent_proto::ThreadId("thr_a".into()), node: agent_proto::NodeId("nod_1".into()), text: "…".into() };
    d.send(&DaemonFrame::Delta { delta: agent_proto::Delta::Text { thread: agent_proto::ThreadId("thr_b".into()), node: agent_proto::NodeId("nod_2".into()), text: "x".into() } }).await;
    d.send(&DaemonFrame::Delta { delta: delta.clone() }).await;
    let e = ev.next().await;
    assert_eq!((e.event.as_str(), e.id), ("delta", None));
    assert!(matches!(&e.data, StreamEvent::Delta { delta: got, .. } if *got == delta));

    // What the machine is using: to everyone on the owner's stream, without an id, within its bounds.
    let gauge = |used, total| Some(agent_proto::Gauge { used, total });
    d.send(&DaemonFrame::Usage { usage: agent_proto::MachineUsage { cpu: 250, memory: gauge(9, 8), disk: gauge(1, 40), cleared: None, ports: Vec::new(), runs: 0 } }).await;
    let e = ev.next().await;
    assert_eq!((e.event.as_str(), e.id), ("usage", None));
    let want = agent_proto::MachineUsage { cpu: 100, memory: gauge(8, 8), disk: gauge(1, 40), cleared: None, ports: Vec::new(), runs: 0 };
    assert!(matches!(&e.data, StreamEvent::Usage { machine, usage } if machine.as_str() == id && *usage == want));

    let (s, state) = w.req("GET", "/v1/code/agents/acme/state?threads=thr_b", None, &w.owner).await;
    assert_eq!(s, StatusCode::OK);
    let state: agent_proto::State = serde_json::from_value(state).unwrap();
    let ids: Vec<&str> = state.entities.iter().map(|m| m.entity.id()).collect();
    assert_eq!(ids, ["prj_1", "thr_b", "nod_2", "thr_a"]);
    assert!(state.entities.iter().all(|m| m.machine.as_str() == id));
    assert_eq!(state.machines.len(), 1);
    assert!(state.machines[0].online);
    assert!(state.cursor >= state.entities.iter().map(|m| m.cursor).max().unwrap());

    // A removal is a tombstone on the stream and gone from the snapshot.
    let gone = entity(json!({ "kind": "removed", "entity": "thread", "id": "thr_b" }));
    d.upsert(vec![stamped(7, gone)]).await;
    assert!(matches!(ev.entity().await.1, Entity::Removed(_)));
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    let ids: Vec<&str> = state["entities"].as_array().unwrap().iter().map(|m| m["entity"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["prj_1", "thr_a"]);

    // Other owners and anonymous callers see nothing.
    assert_eq!(w.req("GET", "/v1/code/agents/acme/state", None, &w.other).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.a.req("GET", "/v1/code/agents/acme/events", None, None).await.0, StatusCode::NOT_FOUND);

    // Going away: offline, and the records stay.
    drop(d);
    wait_online(&w, &id, false).await;
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    assert_eq!(state["entities"].as_array().unwrap().len(), 2);
}

/// A stream that reconnects with `Last-Event-ID` gets exactly what it missed, in order, then
/// goes on live; a reconnecting daemon resumes after the newest seq the relay holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_and_daemons_resume_without_loss_or_duplicates() {
    let w = world().await;
    let (_, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    d.upsert(vec![stamped(1, project("prj_1", "x")), stamped(2, thread("thr_a", "a"))]).await;
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    let snapshot = state["cursor"].as_u64().unwrap();

    // Missed while away: three upserts (one record twice) and a machine rename.
    d.upsert(vec![stamped(3, thread("thr_b", "b")), stamped(4, thread("thr_a", "a2"))]).await;
    let (id, _) = (state["machines"][0]["id"].as_str().unwrap().to_string(), ());
    w.req("PATCH", &format!("/v1/code/agents/acme/machines/{id}"), Some(json!({ "name": "renamed" })), &w.owner).await;
    d.upsert(vec![stamped(5, thread("thr_a", "a3"))]).await;

    let mut ev = Events::open(&w.a, "/v1/code/agents/acme/events", &w.owner, Some(snapshot)).await;
    let mut seen = Vec::new();
    let mut last = snapshot;
    for _ in 0..3 {
        let e = ev.next().await;
        let id = e.id.unwrap();
        assert!(id > last, "cursors ascend");
        last = id;
        seen.push(match e.data {
            StreamEvent::Entity(m) => match m.entity {
                Entity::Thread(t) => t.title,
                other => panic!("{other:?}"),
            },
            StreamEvent::Machine { machine, .. } => machine.name,
            other => panic!("{other:?}"),
        });
    }
    // thr_a appears once, at its newest.
    assert_eq!(seen, ["b", "renamed", "a3"]);
    ev.quiet(200).await;
    // Then live.
    d.upsert(vec![stamped(6, project("prj_2", "y"))]).await;
    assert_eq!(ev.entity().await.1.id(), "prj_2");

    // `?after=` works like the header; given both (the canvas reconnecting on the URL it first
    // opened), the stream resumes after the newer.
    let mut ev2 = Events::open(&w.a, &format!("/v1/code/agents/acme/events?after={last}"), &w.owner, None).await;
    assert_eq!(ev2.entity().await.1.id(), "prj_2");
    let mut ev3 = Events::open(&w.a, &format!("/v1/code/agents/acme/events?after={snapshot}"), &w.owner, Some(last)).await;
    assert_eq!(ev3.entity().await.1.id(), "prj_2");
    assert_eq!(w.req("GET", "/v1/code/agents/acme/events?after=x", None, &w.owner).await.0, StatusCode::BAD_REQUEST);

    // The daemon reconnects: resume after the newest seq held.
    drop(d);
    let (_d, from) = Daemon::connect(&w.url, &minted).await;
    assert_eq!(from, 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_go_to_the_daemon_and_come_back() {
    let w = world().await;
    let (id, minted) = w.machine("box").await;
    let path = format!("/v1/code/agents/acme/machines/{id}/commands");
    let cmd = |cid: &str| json!({ "id": cid, "command": { "type": "run.interrupt", "thread": "thr_a" } });

    // Offline.
    let (s, r) = w.req("POST", &path, Some(cmd("c1")), &w.owner).await;
    assert_eq!((s, r["type"].as_str(), r["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("error"), Some("machine_offline")), "{r}");
    assert!(r["error"].is_string());

    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    // The daemon answers whatever it's sent, in reverse order of arrival.
    let daemon = tokio::spawn(async move {
        let mut got = Vec::new();
        while got.len() < 2 {
            match d.recv().await {
                Some(RelayFrame::Command { id, by, command, .. }) => got.push((id, by, command)),
                other => panic!("{other:?}"),
            }
        }
        for (id, by, command) in got.into_iter().rev() {
            let result = match id.as_str() {
                "c2" => Reply::Created { id: format!("{by}:{}", serde_json::to_value(&command).unwrap()["type"].as_str().unwrap()) },
                _ => Reply::Error(agent_proto::ReplyError { code: agent_proto::ErrorCode::Conflict, message: "busy".into() }),
            };
            d.send(&DaemonFrame::Reply { id, result }).await;
        }
        d
    });
    let (a, b) = tokio::join!(w.req("POST", &path, Some(cmd("c2")), &w.agent), w.req("POST", &path, Some(cmd("c3")), &w.owner));
    assert_eq!(a, (StatusCode::OK, json!({ "type": "created", "id": "agent:bot:run.interrupt" })));
    assert_eq!((b.0, b.1["code"].as_str()), (StatusCode::CONFLICT, Some("conflict")));
    let mut d = daemon.await.unwrap();

    // No answer: a timeout. The same id again while it waits shares one send.
    w.a.code.agents.set_command_timeout(Duration::from_millis(300));
    let (t1, t2) = tokio::join!(w.req("POST", &path, Some(cmd("c4")), &w.owner), w.req("POST", &path, Some(cmd("c4")), &w.owner));
    for t in [t1, t2] {
        assert_eq!((t.0, t.1["code"].as_str()), (StatusCode::GATEWAY_TIMEOUT, Some("timeout")));
    }
    assert!(matches!(d.recv().await, Some(RelayFrame::Command { id, .. }) if id == "c4"));
    tokio::time::timeout(Duration::from_millis(200), d.recv()).await.expect_err("sent once");

    // A link that drops while a command waits gets it again on reconnect.
    w.a.code.agents.set_command_timeout(Duration::from_secs(10));
    let w2 = std::sync::Arc::new(w);
    let pending = {
        let (w2, path) = (w2.clone(), path.clone());
        tokio::spawn(async move { w2.req("POST", &path, Some(cmd("c5")), &w2.owner).await })
    };
    assert!(matches!(d.recv().await, Some(RelayFrame::Command { id, .. }) if id == "c5"));
    drop(d);
    let (mut d, _) = Daemon::connect(&w2.url, &minted).await;
    assert!(matches!(d.recv().await, Some(RelayFrame::Command { id, .. }) if id == "c5"));
    d.send(&DaemonFrame::Reply { id: "c5".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));

    // Ids are per sender: another sender's command with an id that is waiting is a conflict (a
    // reply names only its id), not a share in the first one's reply.
    let pending = {
        let (w2, path) = (w2.clone(), path.clone());
        tokio::spawn(async move { w2.req("POST", &path, Some(cmd("c9")), &w2.owner).await })
    };
    assert!(matches!(d.recv().await, Some(RelayFrame::Command { id, .. }) if id == "c9"));
    let (s, r) = w2.req("POST", &path, Some(cmd("c9")), &w2.agent).await;
    assert_eq!((s, r["code"].as_str()), (StatusCode::CONFLICT, Some("conflict")), "{r}");
    d.send(&DaemonFrame::Reply { id: "c9".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
    tokio::time::timeout(Duration::from_millis(200), d.recv()).await.expect_err("the agent's c9 never went out");

    // Who may: the owner's tokens; bad bodies and unknown machines.
    let w = &*w2;
    assert_eq!(w.req("POST", &path, Some(cmd("c6")), &w.other).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.a.req("POST", &path, Some(cmd("c6")), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(w.req("POST", &path, Some(json!({ "id": "c7", "command": { "type": "nope" } })), &w.owner).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(w.req("POST", &path, Some(json!({ "id": "", "command": { "type": "provider.refresh" } })), &w.owner).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(w.req("POST", "/v1/code/agents/acme/machines/mch_nope/commands", Some(cmd("c8")), &w.owner).await.0, StatusCode::NOT_FOUND);
}


fn subthread(id: &str, parent: &str, relation: &str, at: u64) -> Entity {
    let mut v = serde_json::to_value(thread(id, id)).unwrap();
    v["lineage"] = json!({ "parent": parent, "relation": relation, "root": "thr_a" });
    v["created_at"] = json!(at);
    entity(v)
}

/// What a machine mirrored for `thr_a`: a project and thread under the home directory, a subagent
/// tree (`thr_sub` → `thr_grand`), a fork, a run with an image, nodes, a request, a checkpoint
/// and a terminal.
fn share_world() -> Vec<Stamped> {
    let mut proj = serde_json::to_value(project("prj_1", "x")).unwrap();
    proj["path"] = json!("/home/me/src/x");
    proj["repo"] = json!({ "owner": "acme", "repo": "secret-repo" });
    proj["git"] = json!({ "branch": "main", "head": "abc", "dirty": false, "remote": "https://ada:ghp_0123456789abcdefABCD@github.com/acme/secret-repo.git" });
    let mut root = serde_json::to_value(thread("thr_a", "Fix /home/me/src/x")).unwrap();
    root["cwd"] = json!("/home/me/src/x");
    root["queued"] = json!([{ "id": "q1", "text": "later", "at": 5 }]);
    let run = entity(json!({
        "kind": "run", "id": "run_1", "thread": "thr_a", "ordinal": 1, "provider": "codex", "model": null, "status": "completed",
        "prompt": "look at this", "attachments": [{ "name": "shot.png", "mime": "image/png", "data": "aGVsbG8=" }],
        "requested_at": 10, "started_at": 11, "completed_at": 30
    }));
    let tool = entity(json!({
        "kind": "node", "id": "nod_t", "thread": "thr_a", "run": "run_1", "ordinal": 2, "status": "completed", "started_at": 12, "completed_at": 14,
        "body": { "type": "tool", "name": "Bash", "kind": "command", "title": "ls /home/me", "input": { "command": "ls /home/me/src" }, "output": "/home/me/src/x\n", "exit_code": 0 }
    }));
    let leaky = entity(json!({
        "kind": "node", "id": "nod_u", "thread": "thr_a", "run": "run_1", "ordinal": 3, "status": "completed", "started_at": 13, "completed_at": 14,
        "body": { "type": "tool", "name": "Bash", "kind": "command", "title": "build",
            "input": { "command": "cc -I/home/me/inc x.c && curl -H 'Authorization: Bearer rlm_0123456789abcdef0123' https://ada:hunter22@roll.sh" },
            "output": "see file:///home/me/src/x/a.c\nGITHUB_TOKEN=ghp_0123456789abcdefABCD\nAWS AKIAIOSFODNN7EXAMPLE", "exit_code": 0 }
    }));
    let request = entity(json!({
        "kind": "request", "id": "req_1", "thread": "thr_a", "run": "run_1", "node": "nod_r", "status": "resolved", "created_at": 15, "resolved_at": 16,
        "body": { "type": "approval", "action": "command", "title": "Run `cargo test`", "decisions": ["accept", "decline"] },
        "response": { "type": "decision", "decision": "accept" }
    }));
    let checkpoint = entity(json!({ "kind": "checkpoint", "id": "chk_1", "thread": "thr_a", "run": "run_1", "ordinal": 1, "commit": "abc", "stat": { "files": 1, "additions": 2, "deletions": 0 }, "created_at": 30 }));
    let terminal = entity(json!({ "kind": "terminal", "id": "trm_1", "thread": "thr_a", "cwd": "/home/me", "title": "zsh", "status": "running", "cols": 80, "rows": 24, "created_at": 1 }));
    let mut sub_node = serde_json::to_value(node("nod_s", "thr_sub", "child work")).unwrap();
    sub_node["run"] = json!("run_s");
    let items = vec![
        entity(proj),
        entity(root),
        subthread("thr_sub", "thr_a", "subagent", 20),
        subthread("thr_grand", "thr_sub", "subagent", 21),
        subthread("thr_fork", "thr_a", "fork", 22),
        run,
        node("nod_m", "thr_a", "edited /home/me/src/x/lib.rs"),
        tool,
        leaky,
        request,
        checkpoint,
        terminal,
        entity(sub_node),
        node("nod_f", "thr_fork", "fork work"),
    ];
    items.into_iter().enumerate().map(|(i, e)| stamped(i as u64 + 1, e)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shares_freeze_a_redacted_copy_for_anyone_with_the_link() {
    let w = world().await;
    let (_, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    d.upsert(share_world()).await;
    let create = "/v1/code/agents/acme/threads/thr_a/shares";

    // Sharing is the owner's: not its agents, not other owners, not anonymous.
    for (who, want) in [(Some(w.agent.as_str()), StatusCode::FORBIDDEN), (Some(w.other.as_str()), StatusCode::FORBIDDEN), (None, StatusCode::UNAUTHORIZED)] {
        assert_eq!(w.a.req("POST", create, None, who).await.0, want);
    }
    assert_eq!(w.req("POST", "/v1/code/agents/acme/threads/thr_nope/shares", None, &w.owner).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("POST", create, Some(json!({ "subtree": "yes" })), &w.owner).await.0, StatusCode::BAD_REQUEST);

    let (s, one) = w.req("POST", create, None, &w.owner).await;
    assert_eq!(s, StatusCode::CREATED, "{one}");
    let one: agent_proto::ShareSummary = serde_json::from_value(one).unwrap();
    assert!(one.id.starts_with("shr_") && one.id.len() == 28, "{}", one.id);
    assert_eq!(one.url, format!("https://roll.sh/agents/s/{}", one.id));
    assert_eq!((one.threads, one.runs, one.subtree, one.created_by.as_str(), one.title.as_str()), (1, 1, false, "acme", "Fix ~/src/x"));

    // Anyone with the link reads it, never cached.
    let resp = w.a.send(Request::get(format!("/v1/code/agents/shares/{}", one.id)).body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let raw = String::from_utf8(axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap().to_vec()).unwrap();
    assert!(!raw.contains("/home/me"), "a home directory is in the share: {raw}");
    for secret in ["ghp_0123", "rlm_0123", "hunter22", "ada:", "AKIAIOSF", "secret-repo"] {
        assert!(!raw.contains(secret), "{secret} is in the share: {raw}");
    }
    let share: agent_proto::Share = serde_json::from_str(&raw).unwrap();
    assert_eq!((share.owner.as_str(), share.machine.name.as_str(), share.machine.os.as_deref(), share.thread.as_str()), ("acme", "box", Some("linux"), "thr_a"));
    let ids: Vec<&str> = share.entities.iter().map(|e| e.id()).collect();
    assert_eq!(ids, ["prj_1", "thr_a", "run_1", "req_1", "chk_1", "nod_m", "nod_t", "nod_u"], "no terminal, no other thread");
    for e in &share.entities {
        match e {
            Entity::Project(p) => assert!(p.path == "~/src/x" && p.repo.is_none() && p.git.is_none(), "{p:?}"),
            Entity::Thread(t) => assert!(t.cwd == "~/src/x" && t.queued.is_empty(), "{t:?}"),
            Entity::Run(r) => assert_eq!((r.attachments[0].name.as_str(), r.attachments[0].data.as_str()), ("shot.png", "")),
            Entity::Node(n) => match &n.body {
                agent_proto::NodeBody::Message { text } => assert_eq!(text, "edited ~/src/x/lib.rs"),
                agent_proto::NodeBody::Tool(t) if t.title == "build" => assert_eq!(
                    (t.input["command"].as_str(), t.output.as_deref()),
                    (
                        Some("cc -I~/inc x.c && curl -H 'Authorization: Bearer [redacted]' https://[redacted]@roll.sh"),
                        Some("see file://~/src/x/a.c\nGITHUB_TOKEN=ghp_[redacted]\nAWS AKIA[redacted]")
                    )
                ),
                agent_proto::NodeBody::Tool(t) => assert_eq!((t.title.as_str(), t.input["command"].as_str(), t.output.as_deref()), ("ls ~", Some("ls ~/src"), Some("~/src/x\n"))),
                other => panic!("{other:?}"),
            },
            _ => {}
        }
    }

    // With the subagent subtree: children and grandchildren, not forks.
    let (s, all) = w.req("POST", create, Some(json!({ "subtree": true })), &w.owner).await;
    assert_eq!(s, StatusCode::CREATED, "{all}");
    assert_eq!((all["threads"].as_u64(), all["subtree"].as_bool()), (Some(3), Some(true)));
    let (_, tree) = w.a.req("GET", &format!("/v1/code/agents/shares/{}", all["id"].as_str().unwrap()), None, None).await;
    let tree: agent_proto::Share = serde_json::from_value(tree).unwrap();
    let threads: Vec<&str> = tree.entities.iter().filter(|e| matches!(e, Entity::Thread(_))).map(|e| e.id()).collect();
    assert_eq!(threads, ["thr_a", "thr_sub", "thr_grand"]);
    assert!(tree.entities.iter().any(|e| e.id() == "nod_s") && !tree.entities.iter().any(|e| e.id() == "nod_f"));

    // Frozen: later work on the thread doesn't reach it.
    d.upsert(vec![stamped(50, thread("thr_a", "renamed"))]).await;
    let (_, again) = w.a.req("GET", &format!("/v1/code/agents/shares/{}", one.id), None, None).await;
    assert_eq!(again["title"], "Fix ~/src/x");

    // Listed newest first, for the owner's tokens; 404 to everyone else.
    let (s, list) = w.req("GET", "/v1/code/agents/acme/shares", None, &w.agent).await;
    assert_eq!(s, StatusCode::OK);
    let list: Vec<agent_proto::ShareSummary> = serde_json::from_value(list).unwrap();
    assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [all["id"].as_str().unwrap(), one.id.as_str()]);
    assert_eq!(w.req("GET", "/v1/code/agents/acme/shares", None, &w.other).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("GET", "/v1/code/agents/other/shares", None, &w.other).await.1, json!([]));

    // Revoking: the owner's; the link is gone at once.
    let del = format!("/v1/code/agents/acme/shares/{}", one.id);
    assert_eq!(w.req("DELETE", &del, None, &w.agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/other/shares/{}", one.id), None, &w.other).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("DELETE", &del, None, &w.owner).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.a.req("GET", &format!("/v1/code/agents/shares/{}", one.id), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("DELETE", &del, None, &w.owner).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.a.req("GET", "/v1/code/agents/shares/shr_nope", None, None).await.0, StatusCode::NOT_FOUND);

    // A revoked machine's shares stay: they're copies.
    let (_, machines) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
    let mid = machines[0]["id"].as_str().unwrap().to_string();
    assert_eq!(w.req("DELETE", &format!("/v1/code/agents/acme/machines/{mid}"), None, &w.owner).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.a.req("GET", &format!("/v1/code/agents/shares/{}", all["id"].as_str().unwrap()), None, None).await.0, StatusCode::OK);
    assert_eq!(w.req("POST", create, None, &w.owner).await.0, StatusCode::NOT_FOUND, "its records are gone from the mirror");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_shares_are_trimmed_to_fit_or_refused() {
    let w = world().await;
    let (_, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    // 80 commands with 64 KiB of output each: over 4 MiB until the outputs are cut.
    let mut items = vec![stamped(1, project("prj_1", "x")), stamped(2, thread("thr_a", "a"))];
    let out = "x".repeat(64 << 10);
    for i in 0..80u64 {
        items.push(stamped(
            3 + i,
            entity(json!({
                "kind": "node", "id": format!("nod_{i}"), "thread": "thr_a", "run": "run_1", "ordinal": i, "status": "completed", "started_at": i,
                "body": { "type": "tool", "name": "Bash", "kind": "command", "title": "yes", "output": out }
            })),
        ));
    }
    d.upsert(items).await;
    let (s, v) = w.req("POST", "/v1/code/agents/acme/threads/thr_a/shares", None, &w.owner).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert!(v["bytes"].as_u64().unwrap() < 1 << 20, "{v}");
    let (_, share) = w.a.req("GET", &format!("/v1/code/agents/shares/{}", v["id"].as_str().unwrap()), None, None).await;
    assert_eq!(share["trimmed"], true);
    let output = share["entities"][2]["body"]["output"].as_str().unwrap();
    assert!(output.len() < 5000 && output.contains("bytes left out of this share"), "{}", output.len());

    // Messages aren't cut: too much of them is refused.
    let text = "y".repeat(1 << 20);
    let msgs = (0..5u64).map(|i| stamped(200 + i, entity(json!({
        "kind": "node", "id": format!("nod_m{i}"), "thread": "thr_b", "run": "run_2", "ordinal": i, "status": "completed", "started_at": i,
        "body": { "type": "message", "text": text }
    }))));
    let mut items = vec![stamped(199, thread("thr_b", "b"))];
    items.extend(msgs);
    d.upsert(items).await;
    let (s, v) = w.req("POST", "/v1/code/agents/acme/threads/thr_b/shares", None, &w.owner).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("too large to share"), "{v}");
}

/// The canvas as the owner arranged it (`agents/docs.rs`): one opaque JSON object per owner,
/// saved over a revision or last-writer-wins, at most 64 KiB, the owner's alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_canvas_is_kept_per_owner_with_revisions() {
    let w = world().await;
    let path = "/v1/code/agents/acme/canvas";
    // Nothing saved yet.
    let (s, v) = w.req("GET", path, None, &w.owner).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({ "canvas": null, "revision": 0, "updated_at": null }));
    let mut live = Events::open(&w.a, "/v1/code/agents/acme/events", &w.owner, None).await;

    // A round trip: what was saved comes back as it was, with its revision.
    let doc = json!({ "version": 1, "order": { "mch_1": ["prj_b", "prj_a"] }, "view": { "x": -12.5, "y": 40, "zoom": 0.8 }, "note": "ünïcode ✓" });
    let (s, v) = w.req("PUT", path, Some(json!({ "canvas": doc, "revision": 0 })), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!((&v["canvas"], &v["revision"]), (&doc, &json!(1)));
    let at = v["updated_at"].as_i64().unwrap();
    assert!(at > 1_700_000_000_000, "{at}");
    // Other open devices hear it as `canvas` (the settings test covers catching up on reconnect).
    let e = live.next().await;
    assert!(matches!(e.data, StreamEvent::Canvas { revision: 1, cursor, .. } if e.id == Some(cursor)) && e.event == "canvas", "{e:?}");
    let (s, v) = w.req("GET", path, None, &w.owner).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({ "canvas": doc, "revision": 1, "updated_at": at }));
    // Agents read it (it's how the canvas looks), as does admin.
    for who in [w.agent.as_str(), ADMIN] {
        assert_eq!(w.req("GET", path, None, who).await.1["revision"], 1);
    }

    // Over a stale revision: a 409 with what is there now, which stays.
    let (s, v) = w.req("PUT", path, Some(json!({ "canvas": { "version": 1, "stale": true }, "revision": 0 })), &w.owner).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!((&v["canvas"], &v["revision"], &v["updated_at"]), (&doc, &json!(1), &json!(at)));
    assert!(v["error"].as_str().unwrap().contains("revision 1"), "{v}");
    assert_eq!(w.req("GET", path, None, &w.owner).await.1["canvas"], doc);
    // Over the current one, and without a revision (the last writer wins).
    let (s, v) = w.req("PUT", path, Some(json!({ "canvas": { "v": 2 }, "revision": 1 })), &w.owner).await;
    assert_eq!((s, &v["revision"]), (StatusCode::OK, &json!(2)), "{v}");
    let (s, v) = w.req("PUT", path, Some(json!({ "canvas": { "v": 3 } })), &w.owner).await;
    assert_eq!((s, &v["revision"]), (StatusCode::OK, &json!(3)), "{v}");
    let (s, v) = w.req("PUT", path, Some(json!({ "canvas": { "v": 4 }, "revision": null })), ADMIN).await;
    assert_eq!((s, &v["revision"]), (StatusCode::OK, &json!(4)), "{v}");

    // Only objects, and only well-formed bodies.
    for bad in [
        json!({ "canvas": [1, 2] }),
        json!({ "canvas": "x" }),
        json!({ "canvas": null }),
        json!({}),
        json!([{ "canvas": {} }]),
        json!(7),
        json!({ "canvas": {}, "revision": -1 }),
        json!({ "canvas": {}, "revision": "1" }),
    ] {
        let (s, v) = w.req("PUT", path, Some(bad.clone()), &w.owner).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
        assert!(v["error"].is_string(), "{v}");
    }
    let raw = |body: Body, len: Option<usize>| {
        let mut b = Request::put(path).header("authorization", format!("Bearer {}", w.owner)).header("content-type", "application/json");
        if let Some(n) = len {
            b = b.header("content-length", n.to_string());
        }
        b.body(body).unwrap()
    };
    assert_eq!(w.a.send(raw(Body::from("{\"canvas\": {"), None)).await.status(), StatusCode::BAD_REQUEST);

    // At most 64 KiB of JSON: exactly that fits, a byte more is a 413, whether the body says its
    // length or streams it; an endless body is refused without being read to the end.
    let filler = |n: usize| json!({ "canvas": { "f": "x".repeat(n) } });
    let fits = 64 * 1024 - r#"{"f":""}"#.len();
    let (s, v) = w.req("PUT", path, Some(filler(fits)), &w.owner).await;
    assert_eq!((s, &v["revision"]), (StatusCode::OK, &json!(5)), "64 KiB exactly");
    let (s, v) = w.req("PUT", path, Some(filler(fits + 1)), &w.owner).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "{v}");
    assert!(v["error"].as_str().unwrap().contains("65536"), "{v}");
    let endless = futures::stream::repeat_with(|| Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b' '; 16 << 10])));
    let resp = tokio::time::timeout(Duration::from_secs(10), w.a.send(raw(Body::from_stream(endless), None))).await.expect("refused without reading it all");
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(w.a.send(raw(Body::empty(), Some(10 << 20))).await.status(), StatusCode::PAYLOAD_TOO_LARGE, "a declared length past the limit");
    assert_eq!(w.req("GET", path, None, &w.owner).await.1["revision"], 5, "refused saves keep nothing");

    // The owner's alone: agents can't write it, other owners and anonymous callers can't see it,
    // and every owner has a canvas of their own.
    let (s, v) = w.req("PUT", path, Some(json!({ "canvas": {} })), &w.agent).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(w.req("GET", path, None, &w.other).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("PUT", path, Some(json!({ "canvas": {} })), &w.other).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.a.req("GET", path, None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.a.req("PUT", path, Some(json!({ "canvas": {} })), None).await.0, StatusCode::UNAUTHORIZED);
    let (s, v) = w.req("PUT", "/v1/code/agents/other/canvas", Some(json!({ "canvas": { "mine": true }, "revision": 0 })), &w.other).await;
    assert_eq!((s, &v["revision"]), (StatusCode::OK, &json!(1)), "{v}");
    assert_eq!(w.req("GET", "/v1/code/agents/other/canvas", None, &w.owner).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("GET", path, None, &w.owner).await.1["revision"], 5);
    assert_eq!(w.req("GET", "/v1/code/agents/nobody/canvas", None, ADMIN).await.0, StatusCode::NOT_FOUND);
}

/// The owner's agents settings (`agents/docs.rs`): a document of its own beside the canvas (one
/// opaque JSON object per owner, saved over a revision, at most 32 KiB), the owner's alone, and
/// every save goes out on the owner's event stream as `settings`, caught up on reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_settings_are_kept_per_owner_and_go_out_on_the_event_stream() {
    let w = world().await;
    let path = "/v1/code/agents/acme/settings";
    let (s, v) = w.req("GET", path, None, &w.owner).await;
    assert_eq!((s, v), (StatusCode::OK, json!({ "settings": null, "revision": 0, "updated_at": null })));
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    let before = state["cursor"].as_u64().unwrap();
    let events = "/v1/code/agents/acme/events";
    let mut live = Events::open(&w.a, events, &w.owner, None).await;
    let mut agents = Events::open(&w.a, events, &w.agent, None).await;
    let settings_event = |e: Sse| match e.data {
        StreamEvent::Settings { cursor, revision, updated_at } => {
            assert_eq!((e.event.as_str(), e.id), ("settings", Some(cursor)));
            (cursor, revision, updated_at)
        }
        other => panic!("expected a settings event, got {other:?}"),
    };

    let doc = json!({ "version": 1, "notifications": "sound", "confirm_delete": false, "defaults": { "provider": "claude" } });
    let (s, v) = w.req("PUT", path, Some(json!({ "settings": doc, "revision": 0 })), &w.owner).await;
    assert_eq!((s, &v["settings"], &v["revision"]), (StatusCode::OK, &doc, &json!(1)), "{v}");
    let (c1, rev, at) = settings_event(live.next().await);
    assert_eq!((rev, Some(at)), (1, v["updated_at"].as_u64()));
    assert_eq!(settings_event(agents.next().await).1, 1, "agents hear it too");
    assert_eq!(w.req("GET", path, None, &w.owner).await.1["settings"], doc);
    // A sibling of the canvas, not part of it.
    assert_eq!(w.req("GET", "/v1/code/agents/acme/canvas", None, &w.owner).await.1["canvas"], Value::Null);
    // Agents read it (they may follow their owner's preferences) but never change it.
    assert_eq!(w.req("GET", path, None, &w.agent).await.1["settings"], doc);
    let (s, v) = w.req("PUT", path, Some(json!({ "settings": {} })), &w.agent).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("agents settings"), "{v}");

    // Over a stale revision: a 409 with what is there now; refused saves send nothing.
    let (s, v) = w.req("PUT", path, Some(json!({ "settings": { "x": 1 }, "revision": 0 })), &w.owner).await;
    assert_eq!((s, &v["settings"], &v["revision"]), (StatusCode::CONFLICT, &doc, &json!(1)), "{v}");
    for bad in [json!({ "settings": [1] }), json!({ "settings": null }), json!({}), json!({ "canvas": {} })] {
        assert_eq!(w.req("PUT", path, Some(bad.clone()), &w.owner).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let filler = |n: usize| json!({ "settings": { "f": "x".repeat(n) } });
    let fits = 32 * 1024 - r#"{"f":""}"#.len();
    let (s, v) = w.req("PUT", path, Some(filler(fits + 1)), &w.owner).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "{v}");
    assert!(v["error"].as_str().unwrap().contains("32768"), "{v}");
    live.quiet(150).await;
    let (s, v) = w.req("PUT", path, Some(filler(fits)), &w.owner).await;
    assert_eq!((s, &v["revision"]), (StatusCode::OK, &json!(2)), "32 KiB exactly");
    let (c2, rev2, at2) = settings_event(live.next().await);
    assert!(c1 < c2 && rev2 == 2);

    // Every owner has their own, and no one else sees it.
    assert_eq!(w.req("GET", path, None, &w.other).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("PUT", path, Some(json!({ "settings": {} })), &w.other).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.a.req("PUT", path, Some(json!({ "settings": {} })), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(w.req("GET", "/v1/code/agents/other/settings", None, &w.other).await.1["revision"], 0);

    // A stream reconnecting from before the saves gets the last one (one row per owner).
    let mut back = Events::open(&w.a, events, &w.owner, Some(before)).await;
    assert_eq!(settings_event(back.next().await), (c2, 2, at2));
    back.quiet(150).await;
}

/// A machine's settings go to its daemon as `machine.configure` and come back in its `hello`. A
/// credential or an address is refused before it leaves roll (the daemon never sees it), and
/// agent tokens can't change a machine's settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machine_settings_go_to_the_daemon_and_credentials_never_do() {
    let w = std::sync::Arc::new(world().await);
    let (id, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    let path = format!("/v1/code/agents/acme/machines/{id}/commands");
    let configure = |cid: &str, settings: Value| json!({ "id": cid, "command": { "type": "machine.configure", "settings": settings } });

    for leaky in [json!({ "ANTHROPIC_API_KEY": "sk-ant-oops" }), json!({ "OPENAI_BASE_URL": "https://example.test" }), json!({ "HTTPS_PROXY": "http://p" })] {
        let (s, v) = w.req("POST", &path, Some(configure("s1", json!({ "providers": { "claude": { "env": leaky } } }))), &w.owner).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        let error = v["error"].as_str().unwrap();
        assert!(error.contains("config.toml") && !error.contains("sk-ant-oops"), "{v}");
    }
    let good = json!({ "providers": { "codex": { "enabled": false } }, "branch_prefix": "ada", "pull_every": 300 });
    let (s, v) = w.req("POST", &path, Some(configure("s2", good.clone())), &w.agent).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");

    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), configure("s3", good));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    // The first command the daemon gets is the good one: nothing refused went out.
    let Some(RelayFrame::Command { id: cid, command, .. }) = d.recv().await else { panic!("no machine.configure") };
    let Command::MachineConfigure { settings } = *command else { panic!("not machine.configure: {command:?}") };
    assert_eq!(cid, "s3");
    assert_eq!((settings.branch_prefix.as_deref(), settings.pull_every), (Some("ada"), Some(300)));
    assert!(!settings.provider(&ProviderId::codex()).enabled);
    // The daemon applies them and says so in its hello, before its reply.
    let base = SettingsBase {
        worktree_dir: "/home/me/.local/share/roll/agent/worktrees".into(),
        branch_prefix: "roll".into(),
        clone_dir: None,
        pull_every: 60,
        max_depth: 3,
        max_children: 6,
        git_name: None,
        git_email: None,
    };
    let info = MachineInfo {
        settings: Some(Box::new(MachineConfig { set: *settings, base, providers: vec![], config_path: "/home/me/.local/share/roll/agent/config.toml".into(), endpoints: vec![], gateway: None, registry: None })),
        ..info()
    };
    d.send(&DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info }).await;
    d.send(&DaemonFrame::Reply { id: "s3".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
    let (_, state) = w.req("GET", "/v1/code/agents/acme/state", None, &w.owner).await;
    let set = &state["machines"][0]["info"]["settings"]["set"];
    assert_eq!((&set["branch_prefix"], &set["providers"]["codex"]["enabled"]), (&json!("ada"), &json!(false)), "{state}");
}

/// Endpoints on the relay (docs/code/agents.md, "Endpoints"): the owner's profiles keep no key
/// (one sent with a profile is dropped), one is the sandboxes' default, and agents can't change
/// them; `endpoint.set` reaches the daemon with the sealed box exactly as sent, after the relay
/// refused a malformed box or spec itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn endpoint_profiles_keep_no_key_and_sealed_keys_pass_through() {
    let w = std::sync::Arc::new(world().await);
    let base = "/v1/code/agents/acme/endpoints";
    let (s, v) = w.req("GET", base, None, &w.owner).await;
    assert_eq!((s, v), (StatusCode::OK, json!([])));

    let profile = json!({ "name": " CLIProxyAPI ", "kind": "cliproxy", "base_url": "http://100.64.0.7:8317/", "providers": ["claude", "codex"],
        "sandbox_default": true, "key": "sk-should-vanish", "api_key": "sk-should-vanish" });
    let (s, v) = w.req("PUT", &format!("{base}/cliproxy"), Some(profile), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!((v["id"].as_str(), v["name"].as_str(), v["base_url"].as_str()), (Some("cliproxy"), Some("CLIProxyAPI"), Some("http://100.64.0.7:8317")));
    let gw = json!({ "name": "Gateway", "kind": "openai", "base_url": "https://gw.example/v1", "providers": ["codex"], "sandbox_default": true });
    assert_eq!(w.req("PUT", &format!("{base}/gw"), Some(gw), &w.owner).await.0, StatusCode::OK);
    let (_, list) = w.req("GET", base, None, &w.agent).await;
    assert!(!list.to_string().contains("sk-should-vanish"), "{list}");
    let defaults: Vec<&str> = list.as_array().unwrap().iter().filter(|p| p["sandbox_default"] == true).map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(defaults, ["gw"], "one default: {list}");

    // Refused: a bad spec, a key in the URL, an agent, another owner, nobody.
    for bad in [json!({ "name": "x", "kind": "openai", "base_url": "ftp://x" }), json!({ "name": "x", "kind": "openai", "base_url": "https://u:sk-1@gw" }), json!({ "name": "x" })] {
        assert_eq!(w.req("PUT", &format!("{base}/bad"), Some(bad.clone()), &w.owner).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(w.req("PUT", &format!("{base}/BadId"), Some(json!({ "name": "x", "kind": "openai", "base_url": "https://gw" })), &w.owner).await.0, StatusCode::BAD_REQUEST);
    let ok = json!({ "name": "x", "kind": "openai", "base_url": "https://gw" });
    assert_eq!(w.req("PUT", &format!("{base}/x"), Some(ok.clone()), &w.agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("PUT", &format!("{base}/x"), Some(ok.clone()), &w.other).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("DELETE", &format!("{base}/gw"), None, &w.agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("GET", base, None, &w.other).await.0, StatusCode::NOT_FOUND);
    // At most 32.
    for i in 0..30 {
        assert_eq!(w.req("PUT", &format!("{base}/e{i}"), Some(ok.clone()), &w.owner).await.0, StatusCode::OK);
    }
    let (s, v) = w.req("PUT", &format!("{base}/one-too-many"), Some(ok.clone()), &w.owner).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(w.req("PUT", &format!("{base}/e0"), Some(ok), &w.owner).await.0, StatusCode::OK, "replacing one is fine");
    assert_eq!(w.req("DELETE", &format!("{base}/gw"), None, &w.owner).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.req("DELETE", &format!("{base}/gw"), None, &w.owner).await.0, StatusCode::NOT_FOUND);

    // Applying one: the sealed box goes to the daemon as it was sent.
    let (id, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    let path = format!("/v1/code/agents/acme/machines/{id}/commands");
    let sealed = json!({ "v": 1, "epk": "A".repeat(43), "nonce": "B".repeat(16), "ct": "C".repeat(48) });
    let set = |cid: &str, sealed: Value| {
        json!({ "id": cid, "command": { "type": "endpoint.set", "endpoint": { "id": "cliproxy", "name": "CLIProxyAPI", "kind": "cliproxy", "base_url": "http://100.64.0.7:8317", "providers": ["claude"] }, "key": { "type": "set", "sealed": sealed } } })
    };
    let (s, v) = w.req("POST", &path, Some(set("k0", json!({ "v": 1, "epk": "x", "nonce": "y", "ct": "sk-plaintext" }))), &w.owner).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(!v.to_string().contains("sk-plaintext"), "{v}");
    let (s, v) = w.req("POST", &path, Some(set("k1", sealed.clone())), &w.agent).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), set("k2", sealed.clone()));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    let Some(RelayFrame::Command { id: cid, command, .. }) = d.recv().await else { panic!("no endpoint.set") };
    assert_eq!(cid, "k2", "nothing refused went out");
    let Command::EndpointSet { endpoint, key } = *command else { panic!("not endpoint.set: {command:?}") };
    assert_eq!(endpoint.id, "cliproxy");
    assert_eq!(serde_json::to_value(&key).unwrap(), json!({ "type": "set", "sealed": sealed }));
    d.send(&DaemonFrame::Reply { id: "k2".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
}

/// roll secrets as far as an endpoint's `roll://` key goes: one reference, bound to whoever sets
/// it on machine `box`, readable while they may still reveal it (`gone`: they can't any more).
/// `down`: it can't answer (starting after a restart, a database blip); `asked` counts the reads.
#[derive(Default)]
struct EndpointKeys {
    gone: std::sync::atomic::AtomicBool,
    down: std::sync::atomic::AtomicBool,
    asked: std::sync::atomic::AtomicUsize,
}

impl EndpointKeys {
    /// roll secrets can't answer at the daemon's `hello` (rolld restarting): nothing goes to the
    /// daemon, which keeps what it holds, not even a refusal. Once it answers, the relay asks
    /// again by itself.
    async fn down_at(&self, d: &mut Daemon, hello: &DaemonFrame) {
        use std::sync::atomic::Ordering::SeqCst;
        self.down.store(true, SeqCst);
        let before = self.asked.load(SeqCst);
        d.send(hello).await;
        for _ in 0..500 {
            if self.asked.load(SeqCst) > before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(self.asked.load(SeqCst) > before, "the relay asked roll secrets");
        let sent = tokio::time::timeout(Duration::from_millis(300), d.recv()).await;
        assert!(sent.is_err(), "nothing is sent while roll secrets can't answer: {sent:?}");
        self.down.store(false, SeqCst);
    }
}

#[async_trait::async_trait]
impl code_control::SecretEnv for EndpointKeys {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("not in this test")
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
    async fn bind_machine_key(&self, owner: &str, machine: &str, reference: &str, _: &code_control::SecretsAsker) -> code_control::Result<String> {
        match (owner, machine, reference) {
            ("acme", "box", "roll://production/ANTHROPIC_KEY") => Ok("usr_ada".into()),
            _ => Err(code_control::Error::Forbidden(format!("usr_ada may not reveal {reference}"))),
        }
    }
    async fn machine_key(&self, owner: &str, machine: &str, reference: &str, maker: &str) -> anyhow::Result<code_control::CredentialValue> {
        self.machine_key_digest(owner, machine, reference, maker).await?;
        Ok(code_control::CredentialValue("sk-ant-from-roll-secrets".into()))
    }
    async fn machine_key_digest(&self, owner: &str, machine: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
        assert_eq!((owner, machine, reference, maker), ("acme", "box", "roll://production/ANTHROPIC_KEY", "usr_ada"));
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("roll secrets is starting");
        }
        if self.gone.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(code_control::Refused("maker unreachable: usr_ada, who chose it, can no longer reveal production:/ or can no longer sign in".into()).into());
        }
        Ok("digest-1".into())
    }
}

/// An endpoint's key can be a roll secrets reference (docs/code/agents.md, "Endpoints"): the relay
/// binds it to whoever sets it (refusing what roll secrets refuses, and an `endpoint.key` from
/// anyone but itself), then sends the value sealed to the daemon after its `hello`, opened only
/// with the daemon's key. While roll secrets can't answer (starting), nothing is sent; once the
/// maker can't read it, the relay says why and the daemon gets no key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_endpoints_roll_key_reaches_the_daemon_sealed_while_its_maker_may_read_it() {
    let w = std::sync::Arc::new(world().await);
    let secrets = std::sync::Arc::new(EndpointKeys::default());
    w.a.code.set_secret_env(secrets.clone());
    let (id, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    let path = format!("/v1/code/agents/acme/machines/{id}/commands");
    let spec = |r: &str| json!({ "id": "cliproxy", "name": "CLIProxyAPI", "kind": "cliproxy", "base_url": "http://100.64.0.7:8317", "providers": ["claude"], "key_ref": r });
    let set = |cid: &str, r: &str| json!({ "id": cid, "command": { "type": "endpoint.set", "endpoint": spec(r) } });

    let (s, v) = w.req("POST", &path, Some(set("r0", " roll://production/ANTHROPIC_KEY")), &w.owner).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = w.req("POST", &path, Some(set("r1", "roll://production/OTHER_KEY")), &w.owner).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "roll secrets says who may choose it: {v}");
    let forged = json!({ "id": "r2", "command": { "type": "endpoint.key", "endpoint": "cliproxy", "key": { "type": "refused", "reason": "x" } } });
    assert_eq!(w.req("POST", &path, Some(forged), &w.owner).await.0, StatusCode::FORBIDDEN);
    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), set("r3", "roll://production/ANTHROPIC_KEY"));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    let Some(RelayFrame::Command { id: cid, command, .. }) = d.recv().await else { panic!("no endpoint.set") };
    assert_eq!(cid, "r3", "nothing refused went out");
    let Command::EndpointSet { endpoint, .. } = *command else { panic!("not endpoint.set: {command:?}") };
    assert_eq!(endpoint.roll_ref(), Some("roll://production/ANTHROPIC_KEY"));

    // The daemon keeps it and says so in its hello: the relay then sends the value, sealed to it.
    let seal = agent_host::endpoints::SealKey::generate();
    let base = SettingsBase {
        worktree_dir: "/home/me/.local/share/roll/agent/worktrees".into(),
        branch_prefix: "roll".into(),
        clone_dir: None,
        pull_every: 60,
        max_depth: 3,
        max_children: 6,
        git_name: None,
        git_email: None,
    };
    let shown = agent_proto::EndpointInfo { spec: endpoint, key: agent_proto::KeyState::Reference, models: vec![], checked_at: None, error: None };
    let config = MachineConfig { set: Default::default(), base, providers: vec![], config_path: "/home/me/config.toml".into(), endpoints: vec![shown], gateway: None, registry: None };
    let hello = DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info: MachineInfo { settings: Some(Box::new(config)), seal_key: Some(seal.public()), ..info() } };
    d.send(&DaemonFrame::Reply { id: "r3".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
    secrets.down_at(&mut d, &hello).await;
    let Some(RelayFrame::Command { id: cid, command, by, .. }) = d.recv().await else { panic!("no endpoint.key") };
    let Command::EndpointKey { endpoint, key: agent_proto::RefKey::Set { sealed } } = *command else { panic!("not a key: {command:?}") };
    assert_eq!((endpoint.as_str(), by.as_str()), ("cliproxy", "roll"));
    assert!(!serde_json::to_string(&sealed).unwrap().contains("sk-ant"));
    let opened = seal.open_with(&agent_proto::SealedSecret::ref_context("cliproxy"), &sealed).unwrap();
    assert_eq!(opened.expose(), "sk-ant-from-roll-secrets");
    assert!(seal.open("cliproxy", &sealed).is_err(), "never opens as a browser-sealed key");
    d.send(&DaemonFrame::Reply { id: cid, result: Reply::Ok }).await;

    // Its maker can't read it any more: at the next hello, the daemon is told why, with no key.
    secrets.gone.store(true, std::sync::atomic::Ordering::SeqCst);
    d.send(&hello).await;
    let Some(RelayFrame::Command { command, .. }) = d.recv().await else { panic!("no refusal") };
    let Command::EndpointKey { key: agent_proto::RefKey::Refused { reason }, .. } = *command else { panic!("not a refusal: {command:?}") };
    assert!(reason.contains("can no longer reveal"), "{reason}");
}

/// The model gateway's upstream key can be a roll secrets reference too (docs/code/gateway.md,
/// "Upstreams"): `gateway.configure` binds it to the sender (refusing what roll secrets refuses,
/// and a `gateway.upstream_key` from anyone but the relay); after the host's `hello` the value goes
/// sealed to it with the upstream's own context (none while roll secrets can't answer, which would
/// bar its provider), and once the maker can't read it the next `hello` sends the refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gateway_upstreams_roll_key_reaches_the_host_sealed_while_its_maker_may_read_it() {
    let w = std::sync::Arc::new(world().await);
    let secrets = std::sync::Arc::new(EndpointKeys::default());
    w.a.code.set_secret_env(secrets.clone());
    let (id, minted) = w.machine("box").await;
    let (mut d, _) = Daemon::connect(&w.url, &minted).await;
    let path = format!("/v1/code/agents/acme/machines/{id}/commands");
    let upstream = |r: &str| agent_proto::UpstreamSpec {
        id: "anthropic".into(),
        name: "Anthropic".into(),
        kind: agent_proto::UpstreamKind::Anthropic,
        base_url: None,
        region: None,
        project: None,
        models: vec![],
        responses: false,
        headers: vec![],
        allow_private: false,
        key_ref: Some(r.into()),
        disabled: false,
        provider: None,
        cloak: None,
        priority: None,
        weight: None,
        disable_cooling: None,
    };
    let configure = |cid: &str, r: &str| {
        let settings = agent_proto::GatewaySettings { upstreams: vec![upstream(r)], ..Default::default() };
        json!({ "id": cid, "command": serde_json::to_value(Command::GatewayConfigure { settings: Box::new(settings) }).unwrap() })
    };

    let (s, v) = w.req("POST", &path, Some(configure("g0", "roll://production/OTHER_KEY")), &w.owner).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "roll secrets says who may choose it: {v}");
    let forged = json!({ "id": "g1", "command": { "type": "gateway.upstream_key", "upstream": "anthropic", "key": { "type": "refused", "reason": "x" } } });
    assert_eq!(w.req("POST", &path, Some(forged), &w.owner).await.0, StatusCode::FORBIDDEN);
    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), configure("g2", "roll://production/ANTHROPIC_KEY"));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    let Some(RelayFrame::Command { id: cid, command, .. }) = d.recv().await else { panic!("no gateway.configure") };
    assert_eq!(cid, "g2", "nothing refused went out");
    let Command::GatewayConfigure { settings } = *command else { panic!("not gateway.configure: {command:?}") };

    // The host runs it and says so in its hello: the relay then sends the value, sealed to it.
    let seal = agent_host::endpoints::SealKey::generate();
    let base = SettingsBase {
        worktree_dir: "/home/me/.local/share/roll/agent/worktrees".into(),
        branch_prefix: "roll".into(),
        clone_dir: None,
        pull_every: 60,
        max_depth: 3,
        max_children: 6,
        git_name: None,
        git_email: None,
    };
    let gateway = agent_proto::GatewayInfo { settings: *settings, keys: vec![], clients: vec![], run: Default::default(), signins: vec![], accounts: vec![] };
    let config = MachineConfig { set: Default::default(), base, providers: vec![], config_path: "/home/me/config.toml".into(), endpoints: vec![], gateway: Some(Box::new(gateway)), registry: None };
    let hello = DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info: MachineInfo { settings: Some(Box::new(config)), seal_key: Some(seal.public()), ..info() } };
    d.send(&DaemonFrame::Reply { id: "g2".into(), result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
    secrets.down_at(&mut d, &hello).await;
    let Some(RelayFrame::Command { id: cid, command, by, .. }) = d.recv().await else { panic!("no gateway.upstream_key") };
    let Command::GatewayUpstreamKey { upstream, key: agent_proto::RefKey::Set { sealed } } = *command else { panic!("not a key: {command:?}") };
    assert_eq!((upstream.as_str(), by.as_str()), ("anthropic", "roll"));
    let opened = seal.open_with(&agent_proto::gateway::upstream_ref_context("anthropic"), &sealed).unwrap();
    assert_eq!(opened.expose(), "sk-ant-from-roll-secrets");
    assert!(seal.open_with(&agent_proto::gateway::upstream_key_context("anthropic"), &sealed).is_err(), "never opens as a browser-sealed key");
    d.send(&DaemonFrame::Reply { id: cid, result: Reply::Ok }).await;

    // Its maker can't read it any more: at the next hello, the host is told why, with no key.
    secrets.gone.store(true, std::sync::atomic::Ordering::SeqCst);
    d.send(&hello).await;
    let Some(RelayFrame::Command { command, .. }) = d.recv().await else { panic!("no refusal") };
    let Command::GatewayUpstreamKey { key: agent_proto::RefKey::Refused { reason }, .. } = *command else { panic!("not a refusal: {command:?}") };
    assert!(reason.contains("can no longer reveal"), "{reason}");
}

/// The pickers' roll code rows (`GET …/lookup/code/{repos,agents}`): the owner's repos (newest
/// first, found by name or `owner/name`) and its agents (the `agent:<name>` tokens an automation
/// acts as, never another owner's), always current, for who manages the owner.
#[tokio::test]
async fn pickers_list_the_owners_repos_and_agents() {
    let w = world().await;
    for (owner, name) in [("acme", "api"), ("acme", "web"), ("other", "secret")] {
        let (s, v) = w.a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name, "description": format!("the {name}") })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let (s, v) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos", None, &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let names: Vec<&str> = v["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 2, "only acme's: {v}");
    assert!(names.contains(&"api") && names.contains(&"web"));
    let (_, v) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos?q=we", None, &w.owner).await;
    assert_eq!(v["items"], json!([{ "id": "web", "label": "web", "key": "acme/web", "hint": "the web", "icon": "repo" }]));
    let (_, v) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos?ids=acme/api", None, &w.owner).await;
    assert_eq!(v["items"][0]["id"], "api");
    let (_, v) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos?limit=1", None, &w.owner).await;
    assert_eq!((v["items"].as_array().unwrap().len(), v["next"].as_str()), (1, Some("1")));
    // A repo made now shows at once (roll's rows aren't cached).
    let (s, _) = w.a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "cli" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, v) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos?q=cli", None, &w.owner).await;
    assert_eq!(v["items"][0]["id"], "cli");

    let (_, v) = w.req("GET", "/v1/code/agents/acme/lookup/code/agents", None, &w.owner).await;
    assert_eq!(v["items"], json!([{ "id": "bot", "label": "bot", "key": "agent:bot", "icon": "agent" }]));
    let (s, _) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos", None, &w.agent).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "agents don't manage the owner");
    let (s, _) = w.req("GET", "/v1/code/agents/acme/lookup/code/repos", None, &w.other).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = w.req("GET", "/v1/code/agents/acme/lookup/code/branches", None, &w.owner).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// Roles (docs/code/agents.md, "Roles"): a machine's role, colour and tags are set with its name
/// (presets by any spelling, anything else a custom role), and Management drives a bot's home: a
/// bot made with no home follows the role, read fresh (it moves when the role does), while a home
/// someone chose stays. Agent tokens can't set a role.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_management_role_is_a_new_bots_home_read_fresh() {
    let w = world().await;
    let (studio, _) = w.machine("studio").await;
    let (rack, _) = w.machine("rack").await;
    let patch = |id: &str| format!("/v1/code/agents/acme/machines/{id}");
    let (s, v) = w.req("PATCH", &patch(&studio), Some(json!({ "role": "Management", "color": "lime", "tags": ["eu", " EU ", "gpu"] })), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["appearance"], json!({ "color": "lime", "role": "management", "tags": ["eu", "gpu"] }));
    assert_eq!(w.req("PATCH", &patch(&rack), Some(json!({ "role": "eval box" })), &w.owner).await.1["appearance"]["role"], "eval box");
    assert_eq!(w.req("PATCH", &patch(&rack), Some(json!({ "role": "development" })), &w.agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("PATCH", &patch(&rack), Some(json!({ "color": "orange" })), &w.owner).await.0, StatusCode::BAD_REQUEST);

    let (s, v) = w.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "ops", "provider": "claude" })), &w.owner).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!((v["home"]["kind"].as_str(), v["home"]["id"].as_str()), (Some("role"), Some(studio.as_str())), "{v}");
    let (_, v) = w.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "pinned", "provider": "claude", "home": { "kind": "sandbox" } })), &w.owner).await;
    assert_eq!(v["home"]["kind"], "sandbox", "a home someone chose wins: {v}");

    // The role moves: the bot follows it on its next read, the pinned one doesn't.
    w.req("PATCH", &patch(&studio), Some(json!({ "role": null })), &w.owner).await;
    w.req("PATCH", &patch(&rack), Some(json!({ "role": "management" })), &w.owner).await;
    let (_, v) = w.req("GET", "/v1/code/agents/acme/bots/ops", None, &w.owner).await;
    assert_eq!(v["home"]["id"].as_str(), Some(rack.as_str()), "{v}");
    let (_, v) = w.req("GET", "/v1/code/agents/acme/bots/pinned", None, &w.owner).await;
    assert_eq!(v["home"]["kind"], "sandbox", "{v}");
}
