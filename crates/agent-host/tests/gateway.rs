//! roll's model gateway in the daemon (`src/gateway.rs`, `orchestrator/gateway.rs`,
//! docs/code/gateway.md): hosting it (configure, upstream keys sealed to this daemon, client keys
//! sealed to the machine that uses them, revoke, remove, `hello`, a restart) against a mock
//! Anthropic upstream on loopback, and the member side (the fallback health check and the
//! attribution headers) on fake providers.

mod common;

use agent_host::provider::fake::FakeProvider;
use agent_host::{Daemon, Outbound};
use agent_proto::*;
use common::*;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const UPSTREAM_KEY: &str = "sk-ant-gateway-upstream-5b1e";

/// What the mock upstream was sent: the key headers and any `x-roll-*` header.
#[derive(Default)]
struct Seen {
    keys: Vec<String>,
    roll_headers: Vec<String>,
}

/// An Anthropic stand-in: `POST /v1/messages` answers a Messages response with usage when the
/// key is [`UPSTREAM_KEY`] (401 otherwise); `GET /v1/models` lists one model.
async fn mock_anthropic() -> (String, Arc<Mutex<Seen>>) {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    let seen = Arc::new(Mutex::new(Seen::default()));
    let note = |seen: &Arc<Mutex<Seen>>, headers: &HeaderMap| -> bool {
        let key = headers.get("x-api-key").or_else(|| headers.get("authorization")).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let mut s = seen.lock().unwrap();
        s.roll_headers.extend(headers.keys().filter(|k| k.as_str().starts_with("x-roll-")).map(|k| k.to_string()));
        let ok = key == UPSTREAM_KEY || key == format!("Bearer {UPSTREAM_KEY}");
        s.keys.push(key);
        ok
    };
    let (a, b) = (seen.clone(), seen.clone());
    let app = axum::Router::new()
        .route(
            "/v1/messages",
            axum::routing::post(move |headers: HeaderMap, body: axum::Json<Value>| {
                let seen = a.clone();
                async move {
                    if !note(&seen, &headers) {
                        return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "type": "error", "error": { "type": "authentication_error", "message": "bad key" } }))).into_response();
                    }
                    axum::Json(json!({
                        "id": "msg_1", "type": "message", "role": "assistant", "model": body.0["model"],
                        "content": [{ "type": "text", "text": "ok" }], "stop_reason": "end_turn", "stop_sequence": null,
                        "usage": { "input_tokens": 12, "output_tokens": 3 }
                    }))
                    .into_response()
                }
            }),
        )
        .route(
            "/v1/models",
            axum::routing::get(move |headers: HeaderMap| {
                let seen = b.clone();
                async move {
                    if !note(&seen, &headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    axum::Json(json!({ "data": [{ "type": "model", "id": "claude-haiku-4-5", "display_name": "Claude Haiku 4.5" }], "has_more": false })).into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

/// A loopback port nothing listens on right now.
async fn free_port() -> u16 {
    let l = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    l.local_addr().unwrap().port()
}

fn settings(upstream: &str, port: u16) -> GatewaySettings {
    GatewaySettings {
        enabled: true,
        port,
        upstreams: vec![UpstreamSpec {
            id: "anthropic".into(),
            name: "Anthropic".into(),
            kind: UpstreamKind::AnthropicCompatible,
            base_url: Some(upstream.into()),
            region: None,
            project: None,
            models: vec!["claude-*".into()],
            responses: false,
            headers: vec![],
            allow_private: true,
            key_ref: None,
            disabled: false,
            provider: None,
            cloak: None,
            priority: None,
            weight: None,
            disable_cooling: None,
        }],
        ..GatewaySettings::default()
    }
}

async fn gateway(host: &Arc<agent_host::Host>) -> Option<GatewayInfo> {
    host.info().await.settings.and_then(|s| s.gateway).map(|g| *g)
}

/// Waits up to 10 s for the hosted gateway to satisfy `f`.
async fn wait_gateway(host: &Arc<agent_host::Host>, what: &str, f: impl Fn(&GatewayInfo) -> bool) -> GatewayInfo {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let g = gateway(host).await;
        if let Some(g) = g.as_ref().filter(|g| f(g)) {
            return g.clone();
        }
        assert!(tokio::time::Instant::now() < deadline, "never {what}: {g:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A Messages request through the gateway with `key`: (status, body).
async fn ask(port: u16, key: &str, headers: &[(&str, &str)]) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("http://{}/v1/messages", SocketAddr::from((Ipv4Addr::LOCALHOST, port))))
        .header("anthropic-version", "2023-06-01")
        .bearer_auth(key)
        .json(&json!({ "model": "claude-haiku-4-5", "max_tokens": 8, "messages": [{ "role": "user", "content": "hi" }] }));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let r = req.send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

fn issue(seal_key: &str, machine: &str) -> Command {
    Command::GatewayClientIssue { name: format!("{machine}'s key"), machine: Some(MachineId(machine.into())), seal_key: seal_key.into(), public: false, limits: Default::default(), by: None }
}

/// Hosting: configured, it listens on a free loopback port and says so in `hello`; an upstream's
/// key sealed to this daemon (and only for that upstream) reaches the upstream; a client key is
/// answered sealed to the member's seal key as its `roll-gateway` endpoint key, opens there, and
/// works until revoked; usage is counted by the attribution headers, which never go upstream;
/// everything survives a restart; `gateway.remove` wipes it. No key is ever in `hello`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_hosts_the_gateway_with_sealed_keys() {
    let (upstream, seen) = mock_anthropic().await;
    let home = tempfile::tempdir().unwrap();
    let host = open(home.path(), vec![FakeProvider::new("claude")]).await;
    let mut events = host.subscribe();
    let seal_key = host.info().await.seal_key.unwrap();
    assert!(gateway(&host).await.is_none(), "never set up here");
    assert!(matches!(run(&host, Command::GatewayStatus {}).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })));

    let port = free_port().await;
    let bad = GatewaySettings { listen: vec![Ipv4Addr::UNSPECIFIED.to_string()], ..settings(&upstream, port) };
    assert!(matches!(run(&host, Command::GatewayConfigure { settings: Box::new(bad) }).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })));
    assert_eq!(run(&host, Command::GatewayConfigure { settings: Box::new(settings(&upstream, port)) }).await, Reply::Ok);
    let g = wait_gateway(&host, "listened", |g| matches!(g.run, GatewayRun::Running { .. })).await;
    assert_eq!(g.keys, vec![UpstreamKey { upstream: "anthropic".into(), key: KeyState::None }]);
    let health = reqwest::get(format!("http://{}/health", SocketAddr::from((Ipv4Addr::LOCALHOST, port)))).await.unwrap();
    assert_eq!(health.status(), 200);

    // A box for an endpoint (or for another upstream) never opens as an upstream's key.
    let wrong = agent_host::endpoints::seal(&seal_key, "anthropic", UPSTREAM_KEY).unwrap();
    let r = run(&host, Command::GatewayKey { upstream: "anthropic".into(), key: KeyChange::Set { sealed: wrong } }).await;
    assert!(matches!(&r, Reply::Error(ReplyError { code: ErrorCode::Invalid, message }) if message.contains("sealed to this machine")), "{r:?}");
    let sealed = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::upstream_key_context("anthropic"), UPSTREAM_KEY).unwrap();
    let r = run(&host, Command::GatewayKey { upstream: "nope".into(), key: KeyChange::Set { sealed: sealed.clone() } }).await;
    assert!(matches!(r, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })), "{r:?}");
    assert_eq!(run(&host, Command::GatewayKey { upstream: "anthropic".into(), key: KeyChange::Set { sealed } }).await, Reply::Ok);
    let g = gateway(&host).await.unwrap();
    assert_eq!(g.keys[0].key, KeyState::Sealed);

    // A client key for a member: sealed to its seal key, for its `roll-gateway` endpoint.
    let member = agent_host::endpoints::SealKey::generate();
    let r = run(&host, issue("not-a-seal-key", "mch_member")).await;
    assert!(matches!(r, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "{r:?}");
    let Reply::GatewayClient(issued) = run(&host, issue(&member.public(), "mch_member")).await else { panic!("no client") };
    assert!(issued.client.id.starts_with("gwc_") && issued.client.machine == Some(MachineId("mch_member".into())));
    let client_key = member.open(gateway_limits::ENDPOINT_ID, &issued.sealed).expect("the member opens it as its endpoint key");
    assert!(client_key.expose().starts_with("rgk_"));
    assert!(member.open("anthropic", &issued.sealed).is_err(), "only as the gateway endpoint's key");
    let g = gateway(&host).await.unwrap();
    assert_eq!(g.clients.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec![issued.client.id.as_str()]);

    // Through the gateway: the upstream gets its key and never the attribution headers.
    let (status, body) = ask(port, client_key.expose(), &[("x-roll-thread", "thr_0123456789abcdef"), ("x-roll-project", "prj_0123456789abcdef")]).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["content"][0]["text"], "ok");
    {
        let s = seen.lock().unwrap();
        assert!(s.keys.iter().any(|k| k.contains(UPSTREAM_KEY)), "the upstream got its key");
        assert!(!s.keys.iter().any(|k| k.contains(client_key.expose())), "never the client's");
        assert!(s.roll_headers.is_empty(), "{:?}", s.roll_headers);
    }
    let usage = loop {
        let Reply::GatewayUsage(report) = run(&host, Command::GatewayUsage { from: 0, to: u64::MAX / 2, by: UsageBy::Thread, bucket: UsageBucket::Day, clients: vec![] }).await else { panic!("no usage") };
        if !report.rows.is_empty() {
            break report;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(usage.rows[0].key, "thr_0123456789abcdef");
    assert_eq!((usage.rows[0].input_tokens, usage.rows[0].output_tokens), (12, 3));
    let Reply::GatewayLog { entries } = run(&host, Command::GatewayLog { after: None, before: None, limit: 0, errors: false }).await else { panic!("no log") };
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].machine.as_ref().map(|m| m.0.as_str()), entries[0].status), (Some("mch_member"), 200));
    let Reply::GatewayStatus(status) = run(&host, Command::GatewayStatus {}).await else { panic!("no status") };
    assert!(matches!(status.run, GatewayRun::Running { .. }));
    let Reply::GatewayTested { checks } = run(&host, Command::GatewayTest { upstream: None }).await else { panic!("no test") };
    assert!(checks.len() == 1 && checks[0].ok, "{checks:?}");

    // Kept across a restart: settings, the sealed key and the client.
    // A clean stop (SIGTERM) stops the gateway too.
    host.shutdown().await;
    drop(host);
    let host = open(home.path(), vec![FakeProvider::new("claude")]).await;
    wait_gateway(&host, "listened again", |g| matches!(g.run, GatewayRun::Running { .. }) && g.keys[0].key == KeyState::Sealed).await;
    assert_eq!(ask(port, client_key.expose(), &[]).await.0, 200);

    // Revoked: refused at once.
    assert_eq!(run(&host, Command::GatewayClientRevoke { client: issued.client.id.clone() }).await, Reply::Ok);
    assert_eq!(ask(port, client_key.expose(), &[]).await.0, 401);
    assert!(matches!(run(&host, Command::GatewayClientRevoke { client: issued.client.id.clone() }).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })));
    assert!(gateway(&host).await.unwrap().clients.is_empty());

    // Removed: stopped, forgotten, its directory gone.
    assert_eq!(run(&host, Command::GatewayRemove {}).await, Reply::Ok);
    assert!(gateway(&host).await.is_none());
    assert!(!home.path().join("gateway").exists());
    assert!(reqwest::get(format!("http://{}/health", SocketAddr::from((Ipv4Addr::LOCALHOST, port)))).await.is_err(), "it stopped listening");
    assert_eq!(run(&host, Command::GatewayRemove {}).await, Reply::Ok, "removing nothing is done");

    // Nothing the daemon sent held a key, and agent.db holds the upstream key only while hosted.
    while let Ok(out) = events.try_recv() {
        let text = match out {
            Outbound::Info(i) => serde_json::to_string(&i).unwrap(),
            Outbound::Entity(e) => serde_json::to_string(&e).unwrap(),
            Outbound::Delta(d) => serde_json::to_string(&d).unwrap(),
        };
        assert!(!text.contains(UPSTREAM_KEY) && !text.contains(client_key.expose()), "sent a key: {text}");
    }
    let db = std::fs::read(home.path().join("agent.db")).unwrap();
    assert!(!db.windows(client_key.expose().len()).any(|w| w == client_key.expose().as_bytes()), "the client key is never stored");
}

/// An upstream's `roll://` key (docs/code/gateway.md, "Upstreams"): the daemon never reads it, it
/// takes what roll's relay sends (`gateway.upstream_key`, sealed with its own context). When roll
/// secrets refuses it, that upstream gets no key and the request doesn't go on to another key of
/// the same provider (a second upstream at the same host), and `gateway.status` says why; once
/// the relay sends the value again, it's used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_roll_key_fails_its_upstream_closed_without_another_key_of_its_provider() {
    let (upstream, seen) = mock_anthropic().await;
    let home = tempfile::tempdir().unwrap();
    let host = open(home.path(), vec![FakeProvider::new("claude")]).await;
    let seal_key = host.info().await.seal_key.unwrap();
    let port = free_port().await;
    let mut s = settings(&upstream, port);
    s.upstreams[0].key_ref = Some("roll://production/ANTHROPIC_KEY".into());
    s.upstreams.push(UpstreamSpec { id: "anthropic-2".into(), name: "Anthropic, second key".into(), key_ref: None, ..s.upstreams[0].clone() });
    assert_eq!(run(&host, Command::GatewayConfigure { settings: Box::new(s) }).await, Reply::Ok);
    wait_gateway(&host, "listened", |g| matches!(g.run, GatewayRun::Running { .. })).await;
    let second = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::upstream_key_context("anthropic-2"), UPSTREAM_KEY).unwrap();
    assert_eq!(run(&host, Command::GatewayKey { upstream: "anthropic-2".into(), key: KeyChange::Set { sealed: second } }).await, Reply::Ok);
    let member = agent_host::endpoints::SealKey::generate();
    let Reply::GatewayClient(issued) = run(&host, issue(&member.public(), "mch_member")).await else { panic!("no client") };
    let client_key = member.open(gateway_limits::ENDPOINT_ID, &issued.sealed).unwrap();

    // roll secrets refused it: no key for it, and none of its provider's.
    let reason = "maker unreachable: usr_ada, who chose it, can no longer reveal production:/ or can no longer sign in";
    let refused = Command::GatewayUpstreamKey { upstream: "anthropic".into(), key: RefKey::Refused { reason: reason.into() } };
    assert_eq!(run(&host, refused).await, Reply::Ok);
    let before = seen.lock().unwrap().keys.len();
    let (status, body) = ask(port, client_key.expose(), &[]).await;
    assert_eq!(status, 502, "{body}");
    assert!(body.to_string().contains("no other key of its provider"), "{body}");
    assert_eq!(seen.lock().unwrap().keys.len(), before, "neither key of the provider was sent anything");
    let Reply::GatewayStatus(st) = run(&host, Command::GatewayStatus {}).await else { panic!("no status") };
    let h = st.upstreams.iter().find(|u| u.upstream == "anthropic").unwrap();
    assert!(h.last_error.as_deref().is_some_and(|e| e.contains("can no longer reveal")), "{h:?}");

    // The relay's box: only with its own context, then used.
    let as_sealed_key = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::upstream_key_context("anthropic"), UPSTREAM_KEY).unwrap();
    let r = run(&host, Command::GatewayUpstreamKey { upstream: "anthropic".into(), key: RefKey::Set { sealed: as_sealed_key } }).await;
    assert!(matches!(r, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "{r:?}");
    let from_roll = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::upstream_ref_context("anthropic"), UPSTREAM_KEY).unwrap();
    assert_eq!(run(&host, Command::GatewayUpstreamKey { upstream: "anthropic".into(), key: RefKey::Set { sealed: from_roll } }).await, Reply::Ok);
    let (status, body) = ask(port, client_key.expose(), &[]).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(gateway(&host).await.unwrap().keys[0], UpstreamKey { upstream: "anthropic".into(), key: KeyState::Reference });
}

/// `hello` follows the run state: a port taken by something else is `failed` with why, and a
/// gateway turned off is `stopped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_carries_the_gateways_run_state() {
    let (upstream, _) = mock_anthropic().await;
    let home = tempfile::tempdir().unwrap();
    let host = open(home.path(), vec![FakeProvider::new("claude")]).await;
    let taken = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    let port = taken.local_addr().unwrap().port();
    assert_eq!(run(&host, Command::GatewayConfigure { settings: Box::new(settings(&upstream, port)) }).await, Reply::Ok);
    wait_gateway(&host, "failed to listen", |g| matches!(&g.run, GatewayRun::Failed { error, .. } if !error.is_empty())).await;
    drop(taken);
    let off = GatewaySettings { enabled: false, ..settings(&upstream, port) };
    assert_eq!(run(&host, Command::GatewayConfigure { settings: Box::new(off) }).await, Reply::Ok);
    wait_gateway(&host, "stopped", |g| g.run == GatewayRun::Stopped).await;
    let on = settings(&upstream, free_port().await);
    assert_eq!(run(&host, Command::GatewayConfigure { settings: Box::new(on) }).await, Reply::Ok);
    wait_gateway(&host, "listened", |g| matches!(g.run, GatewayRun::Running { .. })).await;
}

/// A stand-in gateway for members: `/health` answers.
async fn mock_health() -> String {
    let app = axum::Router::new().route("/health", axum::routing::get(|| async { axum::Json(json!({ "ok": true })) }));
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn member_endpoint(base: &str, fallback: bool) -> Command {
    let spec = EndpointSpec {
        id: gateway_limits::ENDPOINT_ID.into(),
        name: "roll gateway on studio".into(),
        kind: EndpointKind::Gateway,
        base_url: base.into(),
        providers: vec![ProviderId::claude()],
        url_env: None,
        key_env: None,
        key_ref: None,
        fallback,
    };
    Command::EndpointSet { endpoint: spec, key: KeyChange::Keep }
}

fn env_of(session: &agent_host::provider::fake::FakeSession) -> Vec<(String, String)> {
    session.config.env.clone()
}

fn var<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
    env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

/// The member side: a provider whose endpoint is a gateway gets per-thread attribution headers;
/// with `fallback`, a gateway that doesn't answer `/health` leaves the provider on its own login
/// (and its status says so) until it answers again; without it the variables stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn members_fall_back_when_the_gateway_is_down_and_name_their_threads() {
    let claude = FakeProvider::new("claude");
    let w = World::new(vec![claude.clone()]).await;
    let dead = format!("http://{}", SocketAddr::from((Ipv4Addr::LOCALHOST, free_port().await)));

    // Down, with fallback: the process starts without the gateway, and the status says why.
    assert_eq!(w.run(member_endpoint(&dead, true)).await, Reply::Ok);
    let t1 = w.thread("claude", Some("one"), false).await;
    let env = env_of(&claude.session(0).await);
    assert_eq!(var(&env, "ANTHROPIC_BASE_URL"), None, "{env:?}");
    assert_eq!(var(&env, "ANTHROPIC_CUSTOM_HEADERS"), None);
    let detail = |info: &MachineInfo| info.providers.iter().find(|p| p.id == ProviderId::claude()).and_then(|p| p.detail.clone());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while detail(&w.host.info().await).as_deref() != Some("roll gateway offline: using its own login") {
        assert!(tokio::time::Instant::now() < deadline, "{:?}", detail(&w.host.info().await));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    w.wait_thread(&t1, |t| t.status == ThreadStatus::Idle).await;

    // Up: the variables, and headers naming the thread and project.
    let up = mock_health().await;
    assert_eq!(w.run(member_endpoint(&up, true)).await, Reply::Ok);
    let t2 = w.thread("claude", Some("two"), false).await;
    let env = env_of(&claude.session(1).await);
    assert_eq!(var(&env, "ANTHROPIC_BASE_URL"), Some(up.as_str()), "{env:?}");
    assert_eq!(var(&env, "ANTHROPIC_CUSTOM_HEADERS"), Some(format!("x-roll-thread: {t2}\nx-roll-project: {}", w.project).as_str()));
    assert_eq!(var(&env, "ROLL_GATEWAY_THREAD"), Some(t2.as_str()));
    assert_eq!(detail(&w.host.info().await).as_deref(), Some("via roll gateway on studio"));
    w.wait_thread(&t2, |t| t.status == ThreadStatus::Idle).await;

    // Down without fallback: requests fail, but the variables stay (no silent switch).
    assert_eq!(w.run(member_endpoint(&dead, false)).await, Reply::Ok);
    w.thread("claude", Some("three"), false).await;
    let env = env_of(&claude.session(2).await);
    assert_eq!(var(&env, "ANTHROPIC_BASE_URL"), Some(dead.as_str()));
    assert!(var(&env, "ANTHROPIC_CUSTOM_HEADERS").is_some());
}

/// A Claude sign-in stand-in: its token endpoint answers a code with tokens.
async fn mock_claude_oauth() -> String {
    let app = axum::Router::new().route(
        "/v1/oauth/token",
        axum::routing::post(|body: axum::Json<Value>| async move {
            if body.0["code"] == "the-code" {
                axum::Json(json!({ "access_token": "at-host-1", "refresh_token": "rt-host-1", "expires_in": 3600, "account": { "uuid": "u-1", "email_address": "ada@example.com" } }))
            } else {
                axum::Json(json!({ "error": "invalid_grant" }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Subscriptions on the host: `gateway.signin.*` needs a gateway here; a browser sign-in's pasted
/// address opens only with that sign-in's context; the account shows in `hello` and
/// `gateway.status` (never a token), as the person's who signed it in, and adds its provider's
/// upstream; `gateway.account.pause` rests it and `gateway.account.remove` signs it out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_signs_subscription_accounts_in() {
    let (upstream, _) = mock_anthropic().await;
    let oauth = mock_claude_oauth().await;
    let home = tempfile::tempdir().unwrap();
    let host = open(home.path(), vec![FakeProvider::new("claude")]).await;
    let seal_key = host.info().await.seal_key.unwrap();
    let start = Command::GatewaySigninStart { provider: SubscriptionProvider::Claude, flow: None, added_by: Some("own_ada".into()) };
    assert!(matches!(run(&host, start.clone()).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })), "no gateway here yet");

    assert_eq!(run(&host, Command::GatewayConfigure { settings: Box::new(settings(&upstream, free_port().await)) }).await, Reply::Ok);
    host.hosted_gateway_for_tests().unwrap().set_provider_base_for_tests(Some(oauth));
    let Reply::GatewaySignin(s) = run(&host, start).await else { panic!("no sign-in") };
    assert_eq!(s.flow, SigninFlow::Browser);
    let state = url::Url::parse(&s.url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    let pasted = format!("the-code#{state}");

    let wrong = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::upstream_key_context("anthropic"), &pasted).unwrap();
    let r = run(&host, Command::GatewaySigninFinish { id: s.id.clone(), sealed: wrong }).await;
    assert!(matches!(r, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "only this sign-in's box opens: {r:?}");
    let sealed = agent_host::endpoints::seal_with(&seal_key, &agent_host::gateway::signin_context(&s.id), &pasted).unwrap();
    let Reply::GatewaySigninStatus(done) = run(&host, Command::GatewaySigninFinish { id: s.id.clone(), sealed }).await else { panic!("no status") };
    assert_eq!((done.state, done.added_by.as_deref()), (SigninState::Done, Some("own_ada")), "{done:?}");
    let Reply::GatewaySigninStatus(again) = run(&host, Command::GatewaySigninStatus { id: s.id.clone() }).await else { panic!("no status") };
    assert_eq!(again.account, done.account);

    let g = wait_gateway(&host, "the account and its upstream", |g| g.accounts.len() == 1 && g.settings.upstream("claude-subscription").is_some()).await;
    assert_eq!((g.accounts[0].email.as_deref(), g.accounts[0].added_by.as_deref()), (Some("ada@example.com"), Some("own_ada")));
    assert!(g.signins.contains(&SubscriptionProvider::Codex));
    let Reply::GatewayStatus(status) = run(&host, Command::GatewayStatus {}).await else { panic!("no status") };
    assert_eq!(status.accounts.len(), 1);
    let shown = format!("{}{}", serde_json::to_string(&host.info().await).unwrap(), serde_json::to_string(&status).unwrap());
    assert!(!shown.contains("at-host-1") && !shown.contains("rt-host-1"), "no token leaves the host");

    assert!(matches!(run(&host, Command::GatewaySigninCancel { id: "gws_nope".into() }).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })));
    let account = g.accounts[0].id.clone();
    let pause = |paused| Command::GatewayAccountPause { account: account.clone(), paused };
    assert_eq!(run(&host, pause(true)).await, Reply::Ok);
    wait_gateway(&host, "paused", |g| g.accounts[0].state == agent_proto::AccountState::Paused).await;
    assert_eq!(run(&host, pause(false)).await, Reply::Ok);
    wait_gateway(&host, "resumed", |g| g.accounts[0].state == agent_proto::AccountState::Ready).await;
    assert_eq!(run(&host, Command::GatewayAccountRemove { account: account.clone() }).await, Reply::Ok);
    wait_gateway(&host, "signed out", |g| g.accounts.is_empty()).await;
    assert!(matches!(run(&host, Command::GatewayAccountRemove { account }).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })));
}

/// Moving the gateway (docs/code/gateway.md, "Moving it"), with this test as roll's relay between
/// two daemons: the old machine seals its upstream key and its account's sign-in to the new
/// machine's seal key (`gateway.export`), and the box, which never holds them readably, opens
/// only on that machine and only for that move (`gateway.import`). The new machine then serves
/// with the same key and account, through a restart too; the old one forgets it all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_gateway_moves_sealed_from_machine_to_machine() {
    let (upstream, seen) = mock_anthropic().await;
    let oauth = mock_claude_oauth().await;
    let (old_home, new_home, other_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let old = open(old_home.path(), vec![FakeProvider::new("claude")]).await;
    let new = open(new_home.path(), vec![FakeProvider::new("claude")]).await;
    let other = open(other_home.path(), vec![FakeProvider::new("claude")]).await;
    let (old_seal, new_seal) = (old.info().await.seal_key.unwrap(), new.info().await.seal_key.unwrap());
    let move_id = "gwm_0123456789abcdef";
    let export = |seal_key: &str| Command::GatewayExport { move_id: move_id.into(), seal_key: seal_key.into() };
    assert!(matches!(run(&old, export(&new_seal)).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })), "no gateway to move yet");

    // The old machine's gateway: a sealed upstream key and a signed-in account.
    assert_eq!(run(&old, Command::GatewayConfigure { settings: Box::new(settings(&upstream, free_port().await)) }).await, Reply::Ok);
    let sealed = agent_host::endpoints::seal_with(&old_seal, &agent_host::gateway::upstream_key_context("anthropic"), UPSTREAM_KEY).unwrap();
    assert_eq!(run(&old, Command::GatewayKey { upstream: "anthropic".into(), key: KeyChange::Set { sealed } }).await, Reply::Ok);
    old.hosted_gateway_for_tests().unwrap().set_provider_base_for_tests(Some(oauth));
    let Reply::GatewaySignin(s) = run(&old, Command::GatewaySigninStart { provider: SubscriptionProvider::Claude, flow: None, added_by: None }).await else { panic!("no sign-in") };
    let state = url::Url::parse(&s.url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    let pasted = agent_host::endpoints::seal_with(&old_seal, &agent_host::gateway::signin_context(&s.id), &format!("the-code#{state}")).unwrap();
    assert!(matches!(run(&old, Command::GatewaySigninFinish { id: s.id.clone(), sealed: pasted }).await, Reply::GatewaySigninStatus(_)));
    let was = wait_gateway(&old, "the account", |g| g.accounts.len() == 1 && g.settings.upstream("claude-subscription").is_some()).await;

    // Exported: only ciphertext, and nothing changed on the old machine.
    assert!(matches!(run(&old, export("not-a-seal-key")).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })));
    let bad_id = Command::GatewayExport { move_id: "../x".into(), seal_key: new_seal.clone() };
    assert!(matches!(run(&old, bad_id).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })));
    let Reply::GatewayExported { sealed: moving } = run(&old, export(&new_seal)).await else { panic!("no box") };
    let wire = serde_json::to_string(&moving).unwrap();
    for secret in [UPSTREAM_KEY, "at-host-1", "rt-host-1"] {
        assert!(!wire.contains(secret), "the box shows {secret}");
    }
    assert!(gateway(&old).await.is_some_and(|g| g.accounts.len() == 1 && g.keys[0].key == KeyState::Sealed));

    // It opens only on the machine it was sealed to, for this move.
    let mut to = was.settings.clone();
    to.port = free_port().await;
    let import = |id: &str| Command::GatewayImport { move_id: id.into(), settings: Box::new(to.clone()), sealed: moving.clone() };
    assert!(matches!(run(&other, import(move_id)).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "another machine can't open it");
    assert!(gateway(&other).await.is_none());
    assert!(matches!(run(&new, import("gwm_another")).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "nor another move");
    assert!(gateway(&new).await.is_none());
    let Reply::GatewayImported(took) = run(&new, import(move_id)).await else { panic!("not imported") };
    assert_eq!((took.accounts, took.keys, took.left.len()), (1, 1, 0), "{took:?}");

    // The new machine serves with the old one's key and account.
    let g = wait_gateway(&new, "running with the key and the account", |g| matches!(g.run, GatewayRun::Running { .. }) && g.accounts.len() == 1).await;
    assert_eq!(g.keys.iter().find(|k| k.upstream == "anthropic").map(|k| k.key), Some(KeyState::Sealed));
    assert_eq!(g.accounts[0].email.as_deref(), Some("ada@example.com"));
    let member = agent_host::endpoints::SealKey::generate();
    let Reply::GatewayClient(issued) = run(&new, issue(&member.public(), "mch_member")).await else { panic!("no client") };
    let client_key = member.open(gateway_limits::ENDPOINT_ID, &issued.sealed).unwrap();
    assert_eq!(ask(to.port, client_key.expose(), &[]).await.0, 200);
    assert!(seen.lock().unwrap().keys.iter().any(|k| k.contains(UPSTREAM_KEY)));

    // Restarted: the same settings, key, account and clients.
    assert_eq!(run(&new, Command::GatewayRestart {}).await, Reply::Ok);
    wait_gateway(&new, "running again", |g| matches!(g.run, GatewayRun::Running { .. }) && g.accounts.len() == 1).await;
    assert_eq!(ask(to.port, client_key.expose(), &[]).await.0, 200);
    assert!(matches!(run(&other, Command::GatewayRestart {}).await, Reply::Error(ReplyError { code: ErrorCode::NotFound, .. })));

    // The relay has the old machine forget it: its account's tokens and key are gone with it.
    assert_eq!(run(&old, Command::GatewayRemove {}).await, Reply::Ok);
    assert!(gateway(&old).await.is_none());
    assert!(!old_home.path().join("gateway").exists());
    let db = std::fs::read(old_home.path().join("agent.db")).unwrap();
    assert!(!db.windows(UPSTREAM_KEY.len()).any(|w| w == UPSTREAM_KEY.as_bytes()), "the old machine kept the key");
}

/// A key for the gateway's public address (docs/code/gateway.md, "The public address"): issued for
/// no machine, sealed to the asker's one-time key with `roll-gateway-public-key` (never opening as
/// an endpoint's key), answered with its hash for the relay; never for a machine. Its limits hold
/// on the host (a model outside its list refused). Moving the gateway keeps it: the same client
/// and key work on the new machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_public_key_is_sealed_to_the_asker_and_moves_with_the_gateway() {
    let (upstream, _) = mock_anthropic().await;
    let (old_home, new_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let old = open(old_home.path(), vec![FakeProvider::new("claude")]).await;
    let new = open(new_home.path(), vec![FakeProvider::new("claude")]).await;
    let (old_seal, new_seal) = (old.info().await.seal_key.unwrap(), new.info().await.seal_key.unwrap());
    let port = free_port().await;
    assert_eq!(run(&old, Command::GatewayConfigure { settings: Box::new(settings(&upstream, port)) }).await, Reply::Ok);
    let sealed = agent_host::endpoints::seal_with(&old_seal, &agent_host::gateway::upstream_key_context("anthropic"), UPSTREAM_KEY).unwrap();
    assert_eq!(run(&old, Command::GatewayKey { upstream: "anthropic".into(), key: KeyChange::Set { sealed } }).await, Reply::Ok);
    let was = wait_gateway(&old, "running", |g| matches!(g.run, GatewayRun::Running { .. })).await;

    let browser = agent_host::endpoints::SealKey::generate();
    let limits = KeyLimits { models: vec!["claude-*".into()], ..KeyLimits::default() };
    let public = |machine: Option<MachineId>| Command::GatewayClientIssue { name: "Ada's laptop".into(), machine, seal_key: browser.public(), public: true, limits: limits.clone(), by: Some("ada".into()) };
    assert!(matches!(run(&old, public(Some(MachineId("mch_member".into())))).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, .. })), "a public key is nobody's machine's");
    let Reply::GatewayClient(issued) = run(&old, public(None)).await else { panic!("no client") };
    assert!(issued.client.public && issued.client.machine.is_none() && issued.client.limits == limits, "{:?}", issued.client);
    assert!(browser.open(gateway_limits::ENDPOINT_ID, &issued.sealed).is_err(), "never as an endpoint's key");
    let key = browser.open_with(gateway::PUBLIC_KEY_CONTEXT, &issued.sealed).expect("the asker opens it");
    let hash = {
        use roll_crypto::sha2::Digest;
        hex::encode(roll_crypto::sha2::Sha256::digest(key.expose().as_bytes()))
    };
    assert_eq!(issued.key_hash.as_deref(), Some(hash.as_str()));
    assert!(key.expose().starts_with("rgk_") && key.expose().len() == 62, "260 random bits and a checksum");
    assert_eq!(issued.client.last4.as_deref(), Some(&key.expose()[58..]));

    // Its limits hold here: a model outside its list is refused before anything goes upstream.
    assert_eq!(ask(port, key.expose(), &[]).await.0, 200);
    let other = reqwest::Client::new()
        .post(format!("http://{}/v1/messages", SocketAddr::from((Ipv4Addr::LOCALHOST, port))))
        .bearer_auth(key.expose())
        .json(&json!({ "model": "gpt-5", "max_tokens": 8, "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 403);

    // Moved: the same client and key on the new machine.
    let move_id = "gwm_00000000000000aa";
    let Reply::GatewayExported { sealed: moving } = run(&old, Command::GatewayExport { move_id: move_id.into(), seal_key: new_seal }).await else { panic!("no box") };
    assert!(!serde_json::to_string(&moving).unwrap().contains(key.expose()));
    let mut to = was.settings.clone();
    to.port = free_port().await;
    assert!(matches!(run(&new, Command::GatewayImport { move_id: move_id.into(), settings: Box::new(to.clone()), sealed: moving }).await, Reply::GatewayImported(_)));
    let g = wait_gateway(&new, "running with the key", |g| matches!(g.run, GatewayRun::Running { .. }) && !g.clients.is_empty()).await;
    assert_eq!(g.clients.iter().map(|c| (c.id.as_str(), c.public)).collect::<Vec<_>>(), vec![(issued.client.id.as_str(), true)]);
    assert_eq!(ask(to.port, key.expose(), &[]).await.0, 200);
}
