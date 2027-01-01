//! The owner's model gateway on the relay (`src/agents/gateway.rs`, docs/code/gateway.md): the
//! plan's routes, joining a machine (the host mints a client key sealed to the member, and the
//! relay passes that box on unchanged in the member's `endpoint.set`), leaving (the endpoint
//! removed, the key revoked), a failed join taking its key back, the host joining itself on
//! loopback, a new sandbox's `hello` joining it, and nothing the relay keeps holding a box. The
//! daemons are test daemons speaking the real protocol over a real socket.

mod common;

use agent_proto::{
    Capabilities, Command, DaemonFrame, ForwardInfo, GatewayClient, IssuedClient, KeyChange, MachineId, MachineInfo, ProviderId, ProviderInfo, RelayFrame, Reply, SealedSecret,
    TunnelFrame, TunnelTarget,
};
use axum::http::StatusCode;
use common::daemon::{Daemon, dial, info};
use common::App;
use serde_json::{Value, json};
use std::sync::Arc;

const ADMIN: &str = "admin-secret";

struct World {
    a: App,
    url: String,
    owner: String,
    agent: String,
}

/// Gateways' public addresses are `<slug>.gateway.localhost` here, served on the test server's port
/// through the layer rolld puts in front of its gate.
const PUBLIC: &str = "http://gateway.localhost";

async fn world() -> World {
    let mut a = common::app_with(|c| {
        c.admin_token = Some(ADMIN.into());
        c.gateway_public_url = Some(PUBLIC.into());
        // The test server has no peer addresses: sources are named the way a proxy would.
        c.trust_forwarded_for = true;
    });
    a.router = a.router.clone().layer(axum::middleware::from_fn_with_state(a.code.clone(), code_control::agents::public::route));
    let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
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
    let url = a.serve().await;
    World { a, url, owner, agent }
}

impl World {
    async fn req(&self, method: &str, path: &str, body: Option<Value>, who: &str) -> (StatusCode, Value) {
        self.a.req(method, path, body, Some(who)).await
    }

    async fn machine(&self, name: &str) -> (String, String) {
        let (s, v) = self.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": name })), &self.owner).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        (v["machine"]["id"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string())
    }
}

/// A seal key's shape (32 bytes, base64url), different per `n`.
fn seal_key(n: u8) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([n; 32])
}

/// A daemon's hello with a seal key and a Claude and a Codex.
fn hello(n: u8) -> MachineInfo {
    let provider = |id: ProviderId, name: &str| ProviderInfo { installed: true, ..ProviderInfo::new(id, name.into(), Capabilities::default()) };
    MachineInfo { seal_key: Some(seal_key(n)), providers: vec![provider(ProviderId::claude(), "Claude Code"), provider(ProviderId::codex(), "Codex")], ..info() }
}

/// Connects a daemon whose hello is `info`.
async fn connect(url: &str, token: &str, info: MachineInfo) -> Daemon {
    let mut d = dial(url, token).await.unwrap();
    d.send(&DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info }).await;
    assert!(matches!(d.recv().await, Some(RelayFrame::Welcome { .. })));
    d
}

/// The next command the daemon gets: (id, command).
async fn command(d: &mut Daemon) -> (String, Command) {
    match d.recv().await {
        Some(RelayFrame::Command { id, command, .. }) => (id, *command),
        other => panic!("expected a command, got {other:?}"),
    }
}

/// A box as the host would seal it: opaque to the relay.
fn sealed_box(tag: &str) -> SealedSecret {
    SealedSecret { v: 1, epk: "E".repeat(43), nonce: "N".repeat(16), ct: format!("{tag}{}", "C".repeat(48)) }
}

fn plan(host: &str, url: &str) -> Value {
    json!({ "host": host, "urls": [{ "label": "Tailscale", "url": url }], "fallback": true, "acknowledged_at": 1_700_000_000_000u64 })
}

/// Every file under `dir` that holds `needle`.
fn files_holding(dir: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())) {
                found.push(path);
            }
        }
    }
    found
}

/// Joining: the host gets `gateway.client.issue` with the member's seal key, and the member gets
/// `endpoint.set` for `roll-gateway` with the host's box exactly as the host sent it; the plan
/// records the client. The host can't change while machines use it, nor can the plan go. Leaving
/// removes the member's endpoint and revokes its key. A join whose member doesn't take the key
/// revokes it again and records why. The host joins itself on loopback. No box is kept anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn joining_passes_the_sealed_box_through_and_leaving_revokes_it() {
    let w = Arc::new(world().await);
    let base = "/v1/code/agents/acme/gateway";
    let (host, host_token) = w.machine("studio").await;
    let (member, member_token) = w.machine("laptop").await;
    let (offline, _) = w.machine("offline").await;
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    let mut m = connect(&w.url, &member_token, hello(2)).await;

    // The plan: the notice acknowledged first, the host one of the owner's machines, an http(s)
    // URL, and members only the relay's (members sent with it are ignored).
    let mut unread = plan(&host, "http://gw.tailnet:8790");
    unread["acknowledged_at"] = json!(0);
    let (s, v) = w.req("PUT", base, Some(unread), &w.owner).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("notice"), "{v}");
    assert_eq!(w.req("PUT", base, Some(plan("mch_nope", "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.req("PUT", base, Some(plan(&host, "ftp://gw")), &w.owner).await.0, StatusCode::BAD_REQUEST);
    let mut with_members = plan(&host, "http://gw.tailnet:8790/");
    with_members["members"] = json!([{ "machine": "mch_sneaky", "url": "http://x", "joined_at": 1 }]);
    let (s, v) = w.req("PUT", base, Some(with_members), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!((v["urls"][0]["url"].as_str(), v["members"].as_array()), (Some("http://gw.tailnet:8790"), None), "{v}");
    assert_eq!(w.req("GET", base, None, &w.owner).await, (StatusCode::OK, v));

    // Refused before anything goes out: an agent, a machine that isn't the owner's, a URL that
    // isn't the plan's.
    let join = |machine: &str, url: Option<&str>| json!({ "machine": machine, "url": url });
    assert_eq!(w.req("POST", &format!("{base}/members"), Some(join(&member, None)), &w.agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("POST", &format!("{base}/members"), Some(join("mch_nope", None)), &w.owner).await.0, StatusCode::NOT_FOUND);
    let loopback = format!("http://{}:8790", std::net::Ipv4Addr::LOCALHOST);
    assert_eq!(w.req("POST", &format!("{base}/members"), Some(join(&member, Some(&loopback))), &w.owner).await.0, StatusCode::BAD_REQUEST);

    let pending = {
        let (w, body) = (w.clone(), join(&member, None));
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/members", Some(body), &w.owner).await })
    };
    let (id, c) = command(&mut h).await;
    let Command::GatewayClientIssue { name, machine, seal_key: to, .. } = c else { panic!("not gateway.client.issue: {c:?}") };
    assert_eq!((name.as_str(), machine, to), ("laptop", Some(MachineId(member.clone())), seal_key(2)));
    let issued = IssuedClient { client: GatewayClient { id: "gwc_0000000000000001".into(), name, machine: Some(MachineId(member.clone())), created_at: 1, ..Default::default() }, sealed: sealed_box("ONE"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(issued.clone()) }).await;
    let (id, c) = command(&mut m).await;
    let Command::EndpointSet { endpoint, key } = c else { panic!("not endpoint.set: {c:?}") };
    assert_eq!((endpoint.id.as_str(), endpoint.name.as_str(), endpoint.kind), ("roll-gateway", "roll gateway on studio", agent_proto::EndpointKind::Gateway));
    assert_eq!((endpoint.base_url.as_str(), endpoint.fallback), ("http://gw.tailnet:8790", true));
    assert_eq!(endpoint.providers, vec![ProviderId::claude(), ProviderId::codex()]);
    assert_eq!(key, KeyChange::Set { sealed: issued.sealed.clone() }, "the box passes unchanged");
    m.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (s, p) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!((p["members"][0]["machine"].as_str(), p["members"][0]["client"].as_str()), (Some(member.as_str()), Some("gwc_0000000000000001")), "{p}");
    assert!(p["members"][0]["error"].is_null());

    // While it's in use: no other host, and the plan stays.
    let (s, v) = w.req("PUT", base, Some(plan(&member, "http://gw.tailnet:8790")), &w.owner).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("remove the machines first"));
    assert_eq!(w.req("DELETE", base, None, &w.owner).await.0, StatusCode::CONFLICT);
    // The same host with other settings is fine, and keeps the members.
    let mut changed = plan(&host, "http://gw.tailnet:8790");
    changed["new_sandboxes"] = json!(true);
    let (s, v) = w.req("PUT", base, Some(changed), &w.owner).await;
    assert_eq!((s, v["members"].as_array().map(Vec::len)), (StatusCode::OK, Some(1)), "{v}");

    // A member that doesn't take the key: the host revokes it again, and the plan says why.
    let pending = {
        let (w, body) = (w.clone(), join(&offline, None));
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/members", Some(body), &w.owner).await })
    };
    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::CONFLICT, "no seal key yet: {v}");
    let mut o = connect(&w.url, &w.machine("flaky").await.1, hello(3)).await;
    let flaky = w.a.req("GET", "/v1/code/agents/acme/machines", None, Some(&w.owner)).await.1.as_array().unwrap().iter().find(|x| x["name"] == "flaky").unwrap()["id"].as_str().unwrap().to_string();
    let pending = {
        let (w, body) = (w.clone(), join(&flaky, None));
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/members", Some(body), &w.owner).await })
    };
    let (id, _) = command(&mut h).await;
    let second = IssuedClient { client: GatewayClient { id: "gwc_0000000000000002".into(), name: "flaky".into(), machine: Some(MachineId(flaky.clone())), created_at: 2, ..Default::default() }, sealed: sealed_box("TWO"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(second) }).await;
    let (id, _) = command(&mut o).await;
    o.send(&DaemonFrame::Reply { id, result: agent_proto::Reply::Error(agent_proto::ReplyError { code: agent_proto::ErrorCode::Invalid, message: "no provider claude on this machine".into() }) }).await;
    let (id, c) = command(&mut h).await;
    assert_eq!(c, Command::GatewayClientRevoke { client: "gwc_0000000000000002".into() }, "taken back");
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (_, p) = w.req("GET", base, None, &w.owner).await;
    let failed = p["members"].as_array().unwrap().iter().find(|x| x["machine"] == flaky.as_str()).unwrap().clone();
    assert!(failed["error"].as_str().unwrap().contains("no provider claude"), "{failed}");
    assert!(failed["client"].is_null());

    // The host joins itself through loopback.
    let pending = {
        let (w, body) = (w.clone(), join(&host, Some(&loopback)));
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/members", Some(body), &w.owner).await })
    };
    let (id, _) = command(&mut h).await;
    let third = IssuedClient { client: GatewayClient { id: "gwc_0000000000000003".into(), name: "studio".into(), machine: Some(MachineId(host.clone())), created_at: 3, ..Default::default() }, sealed: sealed_box("THREE"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(third) }).await;
    let (id, c) = command(&mut h).await;
    let Command::EndpointSet { endpoint, .. } = c else { panic!("not endpoint.set: {c:?}") };
    assert_eq!(endpoint.base_url, loopback);
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);

    // Leaving: the member forgets the endpoint, the host revokes the key.
    let pending = {
        let (w, path) = (w.clone(), format!("{base}/members/{member}"));
        tokio::spawn(async move { w.req("DELETE", &path, None, &w.owner).await })
    };
    let (id, c) = command(&mut m).await;
    assert_eq!(c, Command::EndpointRemove { endpoint: "roll-gateway".into() });
    m.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (id, c) = command(&mut h).await;
    assert_eq!(c, Command::GatewayClientRevoke { client: "gwc_0000000000000001".into() });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (s, p) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{p}");
    assert!(!p["members"].as_array().unwrap().iter().any(|x| x["machine"] == member.as_str()), "{p}");
    assert_eq!(w.req("DELETE", &format!("{base}/members/{member}"), None, &w.owner).await.0, StatusCode::NOT_FOUND);

    // Nothing the relay keeps holds a box (commands are never stored).
    for tag in ["ONE", "TWO", "THREE"] {
        let ct = format!("{tag}{}", "C".repeat(48));
        assert_eq!(files_holding(w.a.dir.path(), &ct), Vec::<std::path::PathBuf>::new(), "{tag}");
    }
}

/// With `new_sandboxes`, a sandbox's first `hello` joins it on its own (the relay sends as `roll`);
/// a machine that isn't a sandbox is left alone. A sandbox roll hosts has no route to the owner's
/// network, so it joins through the relay: a forwarded port to the gateway first, then its
/// endpoint at that port.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_sandbox_joins_the_gateway_on_its_hello() {
    let w = world().await;
    let (host, host_token) = w.machine("studio").await;
    let (laptop, laptop_token) = w.machine("laptop").await;
    let (sandbox, sandbox_token) = w.machine("sandbox-1").await;
    let info = json!({ "local": true, "size": "small", "status": "running" });
    let n = w.a.code.db.sql().execute("UPDATE agent_machines SET sandbox = ? WHERE id = ?", code_sql::params![info.to_string(), sandbox]).unwrap();
    assert_eq!(n, 1);
    // A sandbox roll hosts (on roll's machines) has no route to the owner's network.
    let (hosted, hosted_token) = w.machine("build-box").await;
    let info = json!({ "size": "small", "status": "running" });
    w.a.code.db.sql().execute("UPDATE agent_machines SET sandbox = ? WHERE id = ?", code_sql::params![info.to_string(), hosted]).unwrap();
    let mut p = plan(&host, "http://gw.tailnet:8790");
    p["new_sandboxes"] = json!(true);
    assert_eq!(w.req("PUT", "/v1/code/agents/acme/gateway", Some(p), &w.owner).await.0, StatusCode::OK);
    let mut h = connect(&w.url, &host_token, hello(1)).await;

    // Not a sandbox: nothing.
    let _l = connect(&w.url, &laptop_token, hello(2)).await;
    // A sandbox: joined.
    let mut s = connect(&w.url, &sandbox_token, hello(3)).await;
    let (id, c) = command(&mut h).await;
    let Command::GatewayClientIssue { machine, seal_key: to, .. } = c else { panic!("not gateway.client.issue: {c:?}") };
    assert_eq!((machine, to), (Some(MachineId(sandbox.clone())), seal_key(3)), "the sandbox, not {laptop} or {hosted}");
    let issued = IssuedClient { client: GatewayClient { id: "gwc_00000000000000aa".into(), name: "sandbox-1".into(), machine: Some(MachineId(sandbox.clone())), created_at: 1, ..Default::default() }, sealed: sealed_box("SBX"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(issued.clone()) }).await;
    let (id, c) = command(&mut s).await;
    assert!(matches!(&c, Command::EndpointSet { key, .. } if *key == KeyChange::Set { sealed: issued.sealed.clone() }), "{c:?}");
    s.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (_, p) = w.req("GET", "/v1/code/agents/acme/gateway", None, &w.owner).await;
        if p["members"][0]["client"] == "gwc_00000000000000aa" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{p}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Its next hello doesn't join it again.
    drop(s);
    let _s = connect(&w.url, &sandbox_token, hello(3)).await;
    assert!(tokio::time::timeout(std::time::Duration::from_millis(300), h.recv()).await.is_err(), "joined once");

    // A hosted sandbox: its forwarded port to the gateway, the host's box, its endpoint there.
    let mut hb = connect(&w.url, &hosted_token, hello(4)).await;
    let (id, c) = command(&mut hb).await;
    assert_eq!(c, Command::ForwardListen { forward: "roll-gateway".into(), target: TunnelTarget::Gateway, endpoint: Some("roll-gateway".into()) });
    let port = 41875;
    hb.send(&DaemonFrame::Reply { id, result: Reply::Forward(ForwardInfo { forward: "roll-gateway".into(), target: TunnelTarget::Gateway, port, endpoint: Some("roll-gateway".into()) }) }).await;
    let (id, c) = command(&mut h).await;
    assert!(matches!(&c, Command::GatewayClientIssue { machine: Some(m), .. } if m.0 == hosted), "{c:?}");
    let issued = IssuedClient { client: GatewayClient { id: "gwc_00000000000000bb".into(), name: "build-box".into(), machine: Some(MachineId(hosted.clone())), created_at: 1, ..Default::default() }, sealed: sealed_box("HOSTED"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(issued.clone()) }).await;
    let (id, c) = command(&mut hb).await;
    let Command::EndpointSet { endpoint, key } = c else { panic!("not endpoint.set: {c:?}") };
    assert_eq!((endpoint.base_url.as_str(), key), (format!("http://127.0.0.1:{port}").as_str(), KeyChange::Set { sealed: issued.sealed }));
    hb.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (_, p) = w.req("GET", "/v1/code/agents/acme/gateway", None, &w.owner).await;
        if let Some(m) = p["members"].as_array().unwrap().iter().find(|m| m["machine"] == hosted.as_str())
            && m["client"] == "gwc_00000000000000bb"
        {
            assert_eq!(m["relay"], true, "{p}");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{p}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// `gateway.*` commands through `…/commands`: the relay checks their shape before they reach the
/// host (settings that would listen everywhere, a key that isn't a sealed box, a seal key that
/// isn't one) and agents can't send them; a sealed upstream key reaches the host as it was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gateway_commands_are_checked_before_they_reach_the_host() {
    let w = Arc::new(world().await);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    let path = format!("/v1/code/agents/acme/machines/{host}/commands");
    let cmd = |id: &str, c: Value| json!({ "id": id, "command": c });
    let everywhere = json!({ "type": "gateway.configure", "settings": { "enabled": true, "listen": [std::net::Ipv4Addr::UNSPECIFIED.to_string()] } });
    let plaintext = json!({ "type": "gateway.key", "upstream": "anthropic", "key": { "type": "set", "sealed": { "v": 1, "epk": "x", "nonce": "y", "ct": "sk-ant-plaintext" } } });
    let bad_seal = json!({ "type": "gateway.client.issue", "name": "laptop", "seal_key": "not-a-key" });
    for (i, c) in [everywhere, plaintext, bad_seal].into_iter().enumerate() {
        let (s, v) = w.req("POST", &path, Some(cmd(&format!("bad{i}"), c.clone())), &w.owner).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{c}: {v}");
        assert!(!v.to_string().contains("sk-ant-plaintext"), "{v}");
    }
    let sealed = sealed_box("UPSTREAM");
    let key = json!({ "type": "gateway.key", "upstream": "anthropic", "key": { "type": "set", "sealed": sealed } });
    assert_eq!(w.req("POST", &path, Some(cmd("k0", key.clone())), &w.agent).await.0, StatusCode::FORBIDDEN);
    let pending = {
        let (w, path, body) = (w.clone(), path.clone(), cmd("k1", key));
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    let (id, c) = command(&mut h).await;
    assert_eq!(id, "k1", "nothing refused went out");
    assert_eq!(c, Command::GatewayKey { upstream: "anthropic".into(), key: KeyChange::Set { sealed } });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    assert_eq!(files_holding(w.a.dir.path(), &format!("UPSTREAM{}", "C".repeat(48))), Vec::<std::path::PathBuf>::new());
}

/// A hello that reports a gateway running on the machine (listening on its tailnet too).
fn hello_hosting(n: u8) -> MachineInfo {
    let mut v = serde_json::to_value(hello(n)).unwrap();
    v["settings"] = json!({
        "set": {},
        "base": { "worktree_dir": "/w", "branch_prefix": "roll", "pull_every": 60, "max_depth": 3, "max_children": 6 },
        "providers": [],
        "config_path": "/c/config.toml",
        "gateway": {
            "settings": { "enabled": true, "port": 8790, "listen": ["100.64.0.10"], "upstreams": [{ "id": "anthropic", "name": "Anthropic", "kind": "anthropic" }] },
            "keys": [{ "upstream": "anthropic", "key": "sealed" }],
            "run": { "state": "running", "addresses": ["127.0.0.1:8790"], "since": 1 }
        }
    });
    serde_json::from_value(v).unwrap()
}

/// The next command a daemon gets, past any other frame.
async fn next_command(d: &mut Daemon) -> (String, Command) {
    loop {
        match d.recv().await {
            Some(RelayFrame::Command { id, command, .. }) => return (id, *command),
            Some(_) => continue,
            None => panic!("the link closed"),
        }
    }
}

/// Moving the gateway (`POST …/gateway/move`, docs/code/gateway.md "Moving it"): only the owner
/// moves it, and `gateway.export`/`gateway.import` never go through `…/commands`. The old machine
/// gets the new machine's seal key from the new machine's own hello; its box reaches the new
/// machine unchanged, with the same settings minus the old machine's listen addresses. Until the
/// new machine takes it in, a failure changes nothing (and the new machine drops what it took).
/// Then the plan names the new machine without URLs, members join again through roll, and the old
/// machine forgets the gateway, at its next hello when it can't now. No box is kept anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_passes_the_sealed_box_from_machine_to_machine() {
    let w = Arc::new(world().await);
    let base = "/v1/code/agents/acme/gateway";
    let (old, old_token) = w.machine("studio").await;
    let (new, new_token) = w.machine("box").await;
    let (member, member_token) = w.machine("laptop").await;
    let mut h = connect(&w.url, &old_token, hello_hosting(1)).await;
    let mut n = connect(&w.url, &new_token, hello(2)).await;
    let mut m = connect(&w.url, &member_token, hello(3)).await;
    assert_eq!(w.req("PUT", base, Some(plan(&old, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    let pending = {
        let w = w.clone();
        let body = json!({ "machine": member });
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/members", Some(body), &w.owner).await })
    };
    let (id, _) = next_command(&mut h).await;
    let first = IssuedClient { client: GatewayClient { id: "gwc_0000000000000001".into(), name: "laptop".into(), machine: Some(MachineId(member.clone())), created_at: 1, ..Default::default() }, sealed: sealed_box("OLD"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(first) }).await;
    let (id, _) = next_command(&mut m).await;
    m.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);

    // Only the owner, only to another machine of theirs, and never through `…/commands`.
    let to = json!({ "to": new });
    let path = format!("{base}/move");
    assert_eq!(w.req("POST", &path, Some(to.clone()), &w.agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.req("POST", &path, Some(json!({ "to": old })), &w.owner).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(w.req("POST", &path, Some(json!({ "to": "mch_nope" })), &w.owner).await.0, StatusCode::NOT_FOUND);
    let commands = format!("/v1/code/agents/acme/machines/{old}/commands");
    let export = json!({ "id": "x1", "command": { "type": "gateway.export", "move_id": "gwm_0000000000000001", "seal_key": seal_key(9) } });
    assert_eq!(w.req("POST", &commands, Some(export), &w.owner).await.0, StatusCode::FORBIDDEN);
    let import = json!({ "id": "x2", "command": { "type": "gateway.import", "move_id": "gwm_0000000000000001", "settings": { "enabled": true }, "sealed": sealed_box("X") } });
    assert_eq!(w.req("POST", &format!("/v1/code/agents/acme/machines/{new}/commands"), Some(import), &w.owner).await.0, StatusCode::FORBIDDEN);

    let start = |w: &Arc<World>| {
        let (w, path, body) = (w.clone(), path.clone(), to.clone());
        tokio::spawn(async move { w.req("POST", &path, Some(body), &w.owner).await })
    };
    let fail = |message: &str| Reply::Error(agent_proto::ReplyError { code: agent_proto::ErrorCode::Invalid, message: message.into() });

    // The old machine can't export: nothing happened.
    let pending = start(&w);
    let (id, c) = next_command(&mut h).await;
    let Command::GatewayExport { move_id, seal_key: sealed_to } = c else { panic!("not gateway.export: {c:?}") };
    assert_eq!(sealed_to, seal_key(2), "sealed to the new machine's own key");
    assert!(move_id.starts_with("gwm_"));
    h.send(&DaemonFrame::Reply { id, result: fail("no") }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::BAD_REQUEST);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(200), n.recv()).await.is_err(), "the new machine got nothing");

    // The new machine refuses the box: it drops what it took; the plan stays.
    let pending = start(&w);
    let (id, _) = next_command(&mut h).await;
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayExported { sealed: sealed_box("TRY") } }).await;
    let (id, c) = next_command(&mut n).await;
    assert!(matches!(c, Command::GatewayImport { .. }), "{c:?}");
    n.send(&DaemonFrame::Reply { id, result: fail("the gateway's box: not for this machine") }).await;
    let (id, c) = next_command(&mut n).await;
    assert_eq!(c, Command::GatewayRemove {});
    n.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (_, p) = w.req("GET", base, None, &w.owner).await;
    assert_eq!((p["host"].as_str(), p["members"][0]["client"].as_str()), (Some(old.as_str()), Some("gwc_0000000000000001")), "{p}");

    // Moved.
    let pending = start(&w);
    let (id, c) = next_command(&mut h).await;
    let Command::GatewayExport { move_id, .. } = c else { panic!("not gateway.export: {c:?}") };
    let moving = sealed_box("MOVE");
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayExported { sealed: moving.clone() } }).await;
    let (id, c) = next_command(&mut n).await;
    let Command::GatewayImport { move_id: imported_id, settings, sealed } = c else { panic!("not gateway.import: {c:?}") };
    assert_eq!((imported_id, sealed), (move_id, moving), "the box passes unchanged, for the same move");
    assert_eq!((settings.port, settings.listen.len(), settings.upstreams.len()), (8790, 0, 1), "the same settings, not the old machine's addresses");
    let left = vec![agent_proto::MoveLeft { what: "Claude (ada@example.com)".into(), why: "signed out: sign in again".into() }];
    n.send(&DaemonFrame::Reply { id, result: Reply::GatewayImported(agent_proto::GatewayImported { accounts: 1, keys: 1, left: left.clone() }) }).await;
    // The member joins again, through roll: its forwarded port, then its key from the new machine.
    let (id, c) = next_command(&mut m).await;
    assert!(matches!(c, Command::ForwardListen { target: TunnelTarget::Gateway, .. }), "{c:?}");
    m.send(&DaemonFrame::Reply { id, result: Reply::Forward(ForwardInfo { forward: "roll-gateway".into(), target: TunnelTarget::Gateway, port: 41875, endpoint: Some("roll-gateway".into()) }) }).await;
    let (id, c) = next_command(&mut n).await;
    assert!(matches!(&c, Command::GatewayClientIssue { machine: Some(x), seal_key: k, .. } if x.0 == member && *k == seal_key(3)), "{c:?}");
    let second = IssuedClient { client: GatewayClient { id: "gwc_0000000000000002".into(), name: "laptop".into(), machine: Some(MachineId(member.clone())), created_at: 2, ..Default::default() }, sealed: sealed_box("NEW"), key_hash: None };
    n.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(second) }).await;
    let (id, c) = next_command(&mut m).await;
    assert!(matches!(&c, Command::EndpointSet { endpoint, .. } if endpoint.base_url == "http://127.0.0.1:41875"), "{c:?}");
    m.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    // The old machine doesn't answer its `gateway.remove`: it forgets the gateway at its next hello.
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayRemove {});
    h.send(&DaemonFrame::Reply { id, result: Reply::Error(agent_proto::ReplyError { code: agent_proto::ErrorCode::Timeout, message: "busy".into() }) }).await;
    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!((v["plan"]["host"].as_str(), v["plan"]["urls"].as_array(), v["wiped"].as_bool()), (Some(new.as_str()), None, Some(false)), "{v}");
    assert_eq!((v["plan"]["members"][0]["client"].as_str(), v["plan"]["members"][0]["relay"].as_bool()), (Some("gwc_0000000000000002"), Some(true)), "{v}");
    assert_eq!(v["left"][0]["what"], "Claude (ada@example.com)");
    assert_eq!(w.req("POST", &path, Some(to.clone()), &w.owner).await.0, StatusCode::BAD_REQUEST, "it's there already");

    drop(h);
    let mut h = connect(&w.url, &old_token, hello_hosting(1)).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayRemove {}, "forgotten as it connects");
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    // Once.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let n: i64 = w.a.code.db.sql().query_row("SELECT COUNT(*) FROM agent_gateway_retired", code_sql::params![], |r| r.get::<_, i64>(0)).unwrap();
        if n == 0 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "still to forget");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    drop(h);
    let mut h = connect(&w.url, &old_token, hello(1)).await;
    assert!(tokio::time::timeout(std::time::Duration::from_millis(300), h.recv()).await.is_err(), "forgotten once");

    for tag in ["TRY", "MOVE", "NEW"] {
        let ct = format!("{tag}{}", "C".repeat(48));
        assert_eq!(files_holding(w.a.dir.path(), &ct), Vec::<std::path::PathBuf>::new(), "{tag}");
    }
}

/// Moving from a roll too old to export (a sandbox keeps the image it was made with): the old
/// machine answers `gateway.export` as any older roll answers a command it doesn't know, and the
/// gateway still moves, its settings by `gateway.configure`, nothing sealed. The answer names each
/// key that stayed behind; members join again and the old machine forgets it, as in any move.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_from_a_roll_too_old_to_export_names_what_stayed_and_the_role_follows() {
    let w = Arc::new(world().await);
    let base = "/v1/code/agents/acme/gateway";
    let (old, old_token) = w.machine("model-access").await;
    let (new, new_token) = w.machine("model-access-2").await;
    let (member, member_token) = w.machine("laptop").await;
    let mut h = connect(&w.url, &old_token, hello_hosting(1)).await;
    let mut n = connect(&w.url, &new_token, hello(2)).await;
    let mut m = connect(&w.url, &member_token, hello(3)).await;
    assert_eq!(w.req("PUT", base, Some(plan(&old, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    // The gateway's role is its host's (docs/code/agents.md, "Roles"), and follows it below.
    let role = |w: Arc<World>, id: String| async move {
        let (_, v) = w.req("GET", "/v1/code/agents/acme/machines", None, &w.owner).await;
        v.as_array().unwrap().iter().find(|m| m["id"] == id.as_str()).unwrap()["appearance"]["role"].clone()
    };
    assert_eq!(role(w.clone(), old.clone()).await, "gateway");
    let pending = {
        let w = w.clone();
        let body = json!({ "machine": member });
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/members", Some(body), &w.owner).await })
    };
    let (id, _) = next_command(&mut h).await;
    let first = IssuedClient { client: GatewayClient { id: "gwc_0000000000000001".into(), name: "laptop".into(), machine: Some(MachineId(member.clone())), created_at: 1, ..Default::default() }, sealed: sealed_box("OLD"), key_hash: None };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(first) }).await;
    let (id, _) = next_command(&mut m).await;
    m.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);

    let pending = {
        let w = w.clone();
        let body = json!({ "to": new });
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/move", Some(body), &w.owner).await })
    };
    let (id, c) = next_command(&mut h).await;
    assert!(matches!(c, Command::GatewayExport { .. }), "{c:?}");
    let unknown = Reply::Error(agent_proto::ReplyError { code: agent_proto::ErrorCode::Invalid, message: agent_proto::UNKNOWN_COMMAND.into() });
    h.send(&DaemonFrame::Reply { id, result: unknown }).await;
    // The new machine starts the gateway from the old one's settings, without its addresses.
    let (id, c) = next_command(&mut n).await;
    let Command::GatewayConfigure { settings } = c else { panic!("not gateway.configure: {c:?}") };
    assert_eq!((settings.port, settings.listen.len(), settings.upstreams.len()), (8790, 0, 1));
    n.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    // The member joins again, through roll.
    let (id, c) = next_command(&mut m).await;
    assert!(matches!(c, Command::ForwardListen { target: TunnelTarget::Gateway, .. }), "{c:?}");
    m.send(&DaemonFrame::Reply { id, result: Reply::Forward(ForwardInfo { forward: "roll-gateway".into(), target: TunnelTarget::Gateway, port: 41875, endpoint: Some("roll-gateway".into()) }) }).await;
    let (id, c) = next_command(&mut n).await;
    assert!(matches!(&c, Command::GatewayClientIssue { machine: Some(x), .. } if x.0 == member), "{c:?}");
    let second = IssuedClient { client: GatewayClient { id: "gwc_0000000000000002".into(), name: "laptop".into(), machine: Some(MachineId(member.clone())), created_at: 2, ..Default::default() }, sealed: sealed_box("NEW"), key_hash: None };
    n.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(second) }).await;
    let (id, c) = next_command(&mut m).await;
    assert!(matches!(c, Command::EndpointSet { .. }), "{c:?}");
    m.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayRemove {});
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;

    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!((v["plan"]["host"].as_str(), v["wiped"].as_bool()), (Some(new.as_str()), Some(true)), "{v}");
    assert_eq!(v["plan"]["members"][0]["client"], "gwc_0000000000000002");
    assert_eq!(v["left"], json!([{ "what": "Anthropic's key", "why": agent_proto::gateway::MOVE_OLD_KEY }]), "the sealed key stayed, and says so");
    assert_eq!((role(w.clone(), new.clone()).await, role(w.clone(), old.clone()).await), (json!("gateway"), Value::Null), "the role moved with it");
}

/// A public key's request as the host's gateway would get it: the whole request (head and body)
/// read from the stream's data frames, answering the window as it goes.
async fn read_request(h: &mut Daemon, stream: u32) -> String {
    let mut got = Vec::new();
    loop {
        match h.recv_any().await {
            Err(TunnelFrame::Data { bytes, .. }) => {
                h.send_tunnel(&TunnelFrame::Window { stream, bytes: bytes.len() as u32 }).await;
                got.extend_from_slice(&bytes);
            }
            other => panic!("expected the request's bytes, got {other:?}"),
        }
        let text = String::from_utf8_lossy(&got).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").map(|n| n.trim().parse::<usize>().unwrap())).unwrap_or(0);
            if body.len() >= len {
                return text;
            }
        }
    }
}

/// The public address (`src/agents/public.rs`, docs/code/gateway.md "The public address"): turned
/// on, the owner's gateway has one address (`<owner>-<four letters>`); a new key is minted by the
/// host, sealed to the asker, and only its hash stays on the relay. A request with the key goes to
/// the host over its link (the host opens no port) with roll's, the client's cookies and proxies'
/// headers dropped, and its answer streams back as it comes. Refused at the relay, never reaching
/// the host: no key, an unknown one, a route the gateway doesn't serve, the address turned off, a
/// revoked key and a leaked one. `roll connect`'s lookup answers a live key's address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_public_address_carries_a_keys_requests_to_the_host_until_its_revoked() {
    let w = Arc::new(world().await);
    let base = "/v1/code/agents/acme/gateway";
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    assert_eq!(w.req("PUT", base, Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);

    // On: a manager's call, and the address is the owner's name and four letters.
    assert_eq!(w.req("PUT", &format!("{base}/public"), Some(json!({ "on": true })), &w.agent).await.0, StatusCode::FORBIDDEN);
    let (s, v) = w.req("PUT", &format!("{base}/public"), Some(json!({ "on": true })), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let slug = v["public"]["slug"].as_str().unwrap().to_string();
    assert!(slug.len() == 9 && slug.starts_with("acme-") && slug[5..].bytes().all(|b| b.is_ascii_lowercase()), "{slug}");
    assert_eq!(v["public"]["url"], format!("http://{slug}.gateway.localhost"));
    // Off and on again keeps it.
    assert_eq!(w.req("PUT", &format!("{base}/public"), Some(json!({ "on": true })), &w.owner).await.1["public"]["slug"], slug.as_str());

    // A key: minted on the host for no machine, sealed to the asker's seal key, its hash kept.
    let mint = |name: &'static str| {
        let w = w.clone();
        tokio::spawn(async move { w.req("POST", "/v1/code/agents/acme/gateway/keys", Some(json!({ "name": name, "seal_key": seal_key(9), "limits": { "daily_tokens": 1000 } })), &w.owner).await })
    };
    let issue = async |h: &mut Daemon, id_suffix: &str, tag: &str| -> String {
        let (id, c) = command(h).await;
        let Command::GatewayClientIssue { name, machine, seal_key: to, public, limits, by } = c else { panic!("not gateway.client.issue: {c:?}") };
        assert_eq!((machine, to, public, limits.daily_tokens, by.is_some()), (None, seal_key(9), true, Some(1000), true));
        let key = roll_auth::credentials::new_secret("rgk_");
        let hash = { use roll_crypto::sha2::Digest; hex::encode(roll_crypto::sha2::Sha256::digest(key.as_bytes())) };
        let client = GatewayClient { id: format!("gwc_{id_suffix}"), name, public: true, last4: Some(key[key.len() - 4..].into()), ..Default::default() };
        h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(IssuedClient { client, sealed: sealed_box(tag), key_hash: Some(hash) }) }).await;
        key
    };
    let pending = mint("Ada's laptop");
    let key = issue(&mut h, "00000000000000a1", "PUB").await;
    let (s, made) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{made}");
    assert_eq!((made["client"]["id"].as_str(), made["sealed"]["ct"].as_str(), made["url"].as_str()), (Some("gwc_00000000000000a1"), Some(sealed_box("PUB").ct.as_str()), Some(format!("http://{slug}.gateway.localhost").as_str())));

    let port = w.url.rsplit(':').next().unwrap().to_string();
    let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let at = format!("http://{slug}.gateway.localhost:{port}");
    let http = reqwest::Client::builder().resolve(&format!("{slug}.gateway.localhost"), addr).resolve("gateway.localhost", addr).resolve("nobody-abcd.gateway.localhost", addr).build().unwrap();
    let ask = |key: Option<&str>, path: &str| {
        let mut r = http.post(format!("{at}{path}")).header("content-type", "application/json").body(r#"{"model":"claude-haiku-4-5","stream":true}"#);
        if let Some(k) = key {
            r = r.bearer_auth(k);
        }
        r.send()
    };

    // Refused at the relay: nothing reaches the host (its next frame is the good request's open).
    assert_eq!(ask(None, "/v1/messages").await.unwrap().status(), 401);
    assert_eq!(ask(Some(&roll_auth::credentials::new_secret("rgk_")), "/v1/messages").await.unwrap().status(), 401);
    assert_eq!(ask(Some(&key), "/v1/other").await.unwrap().status(), 404);
    assert_eq!(http.post(format!("http://nobody-abcd.gateway.localhost:{port}/v1/messages")).bearer_auth(&key).send().await.unwrap().status(), 404);

    // `roll connect`'s lookup, on the bare domain.
    let c = http.get(format!("http://gateway.localhost:{port}/v1/connect")).bearer_auth(&key).send().await.unwrap();
    assert_eq!(c.status(), 200);
    assert_eq!(c.json::<Value>().await.unwrap(), json!({ "url": format!("http://{slug}.gateway.localhost"), "name": "Ada's laptop" }));
    assert_eq!(http.get(format!("http://gateway.localhost:{port}/v1/connect")).bearer_auth("rgk_nope").send().await.unwrap().status(), 401);

    // Through: the host gets the request over its link, without roll's, cookies' or proxies' headers.
    let call = {
        let req = http
            .post(format!("{at}/v1/messages"))
            .bearer_auth(&key)
            .header("cookie", "session=s3cret")
            .header("x-roll-gateway-slug", "someone-else")
            .header("x-forwarded-for", "203.0.113.7")
            .header("anthropic-version", "2023-06-01")
            .body(r#"{"model":"claude-haiku-4-5","stream":true}"#);
        tokio::spawn(async move {
            let r = req.send().await.unwrap();
            let (status, kind) = (r.status().as_u16(), r.headers()["content-type"].to_str().unwrap().to_string());
            let mut r = r;
            let first = r.chunk().await.unwrap().unwrap();
            let mut rest = Vec::new();
            while let Some(c) = r.chunk().await.unwrap() {
                rest.extend_from_slice(&c);
            }
            (status, kind, String::from_utf8(first.to_vec()).unwrap(), String::from_utf8(rest).unwrap())
        })
    };
    let stream = match h.recv_any().await {
        Err(TunnelFrame::Open { stream, open }) => {
            assert_eq!((open.target, open.from), (TunnelTarget::Gateway, None));
            stream
        }
        other => panic!("expected the stream's open, got {other:?}"),
    };
    h.send_tunnel(&TunnelFrame::Opened { stream }).await;
    let request = read_request(&mut h, stream).await;
    let lower = request.to_ascii_lowercase();
    assert!(request.starts_with("POST /v1/messages HTTP/1.1\r\n"), "{request}");
    assert!(lower.contains(&format!("authorization: bearer {}", key.to_ascii_lowercase())) && lower.contains("anthropic-version: 2023-06-01"), "{request}");
    assert!(!lower.contains("cookie") && !lower.contains("x-roll-") && !lower.contains("x-forwarded-for") && !lower.contains(&slug), "{request}");
    assert!(request.ends_with(r#"{"model":"claude-haiku-4-5","stream":true}"#), "{request}");
    // The answer streams: the first event reaches the client before the rest is sent.
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
    h.send_tunnel(&TunnelFrame::Data { stream, bytes: format!("{head}b\r\ndata: one\n\n\r\n").into_bytes() }).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!call.is_finished(), "still streaming");
    h.send_tunnel(&TunnelFrame::Data { stream, bytes: b"a\r\ndata: two\n\r\n0\r\n\r\n".to_vec() }).await;
    h.send_tunnel(&TunnelFrame::End { stream }).await;
    assert_eq!(call.await.unwrap(), (200, "text/event-stream".into(), "data: one\n\n".into(), "data: two\n".into()));

    // Off: refused at once; on again.
    assert_eq!(w.req("PUT", &format!("{base}/public"), Some(json!({ "on": false })), &w.owner).await.0, StatusCode::OK);
    assert_eq!(ask(Some(&key), "/v1/messages").await.unwrap().status(), 403);
    assert_eq!(w.req("PUT", &format!("{base}/public"), Some(json!({ "on": true })), &w.owner).await.0, StatusCode::OK);

    // Leaked: refused at once, and the host revokes it.
    let pending = mint("CI");
    let leaked = issue(&mut h, "00000000000000a2", "LEAK").await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    assert_eq!(w.a.code.revoke_leaked_gateway_key(&leaked).as_deref(), Some("a roll gateway key (CI) of acme"));
    assert_eq!(ask(Some(&leaked), "/v1/messages").await.unwrap().status(), 401);
    loop {
        match h.recv_any().await {
            Ok(RelayFrame::Command { id, command, .. }) => {
                assert_eq!(*command, Command::GatewayClientRevoke { client: "gwc_00000000000000a2".into() });
                h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
                break;
            }
            Err(TunnelFrame::Window { .. } | TunnelFrame::End { .. } | TunnelFrame::Close { .. }) => continue,
            other => panic!("expected the leaked key's revoke, got {other:?}"),
        }
    }

    // Revoked by the owner: the host is told, and the next request is refused.
    let revoking = {
        let w = w.clone();
        tokio::spawn(async move { w.req("DELETE", "/v1/code/agents/acme/gateway/keys/gwc_00000000000000a1", None, &w.owner).await.0 })
    };
    let (id, c) = command(&mut h).await;
    assert_eq!(c, Command::GatewayClientRevoke { client: "gwc_00000000000000a1".into() });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(revoking.await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(ask(Some(&key), "/v1/messages").await.unwrap().status(), 401);

    // Keys that don't work from one address make its failures wait, never a key that works from
    // there (one office, one address).
    let pending = mint("Office");
    let office = issue(&mut h, "00000000000000a3", "OFFICE").await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    let from_office = |key: &str| http.post(format!("{at}/v1/messages")).header("x-forwarded-for", "198.51.100.7").bearer_auth(key).body(r#"{"model":"claude-haiku-4-5"}"#);
    for _ in 0..=code_control::agents::public::FREE_FAILURES {
        assert_eq!(from_office("rgk_nope").send().await.unwrap().status(), 401);
    }
    let r = from_office("rgk_nope").send().await.unwrap();
    assert_eq!(r.status(), 429);
    assert!(r.headers().contains_key("retry-after"));
    let call = tokio::spawn(from_office(&office).send());
    let stream = loop {
        match h.recv_any().await {
            Err(TunnelFrame::Open { stream, .. }) => break stream,
            Err(TunnelFrame::Window { .. } | TunnelFrame::End { .. } | TunnelFrame::Close { .. }) => continue,
            other => panic!("expected the office key's request, got {other:?}"),
        }
    };
    h.send_tunnel(&TunnelFrame::Opened { stream }).await;
    read_request(&mut h, stream).await;
    h.send_tunnel(&TunnelFrame::Data { stream, bytes: b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}".to_vec() }).await;
    h.send_tunnel(&TunnelFrame::End { stream }).await;
    assert_eq!(call.await.unwrap().unwrap().status(), 200);

    // The relay never wrote a key down.
    for k in [&key, &leaked, &office] {
        assert_eq!(files_holding(w.a.dir.path(), k), Vec::<std::path::PathBuf>::new());
    }
}

/// A guest can claim one individually limited key. Link previews, other accounts, a failed host
/// and competing claims must never take its place or change what its manager agreed to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_link_yields_one_key_sealed_to_its_recipient() {
    use agent_proto::gateway::PUBLIC_KEY_CONTEXT;
    use agent_proto::seal::{key_pair, open_with, seal_with};
    use roll_auth::credentials::{checksum_ok, new_secret};
    use roll_crypto::sha2::{Digest, Sha256};
    const BASE: &str = "/v1/code/agents/acme/gateway";
    const LINKS: &str = "/v1/code/agents/acme/gateway/links";
    const CLAIM: &str = "/v1/code/agents/acme/gateway/links/claim";
    let w = Arc::new(world().await);
    let (ana, bo, reach) = people(&w);
    let org = w.a.code.owner_or_404("acme").unwrap().id;
    let (host, host_token) = w.machine("studio").await;
    let mut p = plan(&host, "http://gw.local:8790");
    p["member_limits"] = json!({ "models": ["claude-*"], "daily_tokens": 5000 });
    assert_eq!(w.req("PUT", BASE, Some(p), &w.owner).await.0, StatusCode::OK);
    let public = async |on| w.req("PUT", &format!("{BASE}/public"), Some(json!({ "on": on })), &w.owner).await.1;
    let want = json!({ "name": "Lin" });
    let make = async || w.req("POST", LINKS, Some(want.clone()), &w.owner).await;
    let list = async || w.req("GET", LINKS, None, &w.owner).await.1;
    assert_eq!(make().await.0, StatusCode::CONFLICT);
    let bad = json!({"name":"Alex", "limits":{"expires_at":1}, "enable_public":true});
    assert_eq!(w.req("POST", LINKS, Some(bad), &w.owner).await.0, StatusCode::BAD_REQUEST);
    assert!(w.req("GET", BASE, None, &w.owner).await.1.get("public").is_none(), "failed creation must leave the address off");
    let url = public(true).await["public"]["url"].clone();
    assert_eq!(as_person(&w.a, "ana", &ana, "POST", LINKS, Some(want.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(as_person(&w.a, "ana", &ana, "GET", LINKS, None).await.0, StatusCode::FORBIDDEN);
    for bad in [json!({"name": " "}), json!({"name": "Lin", "limits":{"daily_tokens":0}}), json!({"name": "Lin", "limits":{"expires_at":1}})] {
        assert_eq!(w.req("POST", LINKS, Some(bad), &w.owner).await.0, StatusCode::BAD_REQUEST);
    }

    let before = code_sql::now_ms();
    reach.set_role("ana", &ana, &org, true);
    let (s, made) = as_person(&w.a, "ana", &ana, "POST", LINKS, Some(want)).await;
    assert_eq!(s, StatusCode::CREATED);
    let token = made["token"].as_str().unwrap();
    let id = made["link"]["id"].as_str().unwrap();
    assert!(token.starts_with("rgl_") && checksum_ok(token));
    assert!((before + 86_400_000..=code_sql::now_ms() + 86_400_000).contains(&made["link"]["expires_at"].as_i64().unwrap()));
    assert_eq!(list().await, json!([made["link"]]));
    let db = w.a.code.db.sql();
    let hash: String = db.query_row("SELECT token_hash FROM agent_gateway_links WHERE id = ?", [id], |r| r.get(0)).unwrap();
    assert_eq!(hash, hex::encode(Sha256::digest(token)));
    let (secret, browser) = key_pair();
    let claim = json!({ "token": token, "seal_key": browser });
    let exchange = async |body: Value| w.a.req("POST", CLAIM, Some(body), None).await.0;
    assert_eq!(w.a.req("GET", CLAIM, None, None).await.0, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(w.a.req("POST", "/v1/code/agents/ana/gateway/links/claim", Some(claim.clone()), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(exchange(json!({"token": token, "seal_key": browser, "limits": {}})).await, StatusCode::BAD_REQUEST);
    assert_eq!(exchange(json!({"token": token, "seal_key": seal_key(0)})).await, StatusCode::BAD_REQUEST);
    public(false).await;
    assert_eq!(exchange(claim.clone()).await, StatusCode::CONFLICT);
    public(true).await;
    assert_eq!(exchange(claim.clone()).await, StatusCode::SERVICE_UNAVAILABLE, "offline leaves the link usable");
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    let redeem = |b: Value| {
        let w = w.clone();
        tokio::spawn(async move {
            let req = axum::http::Request::post(CLAIM).header("content-type", "application/json").body(axum::body::Body::from(b.to_string())).unwrap();
            w.a.send(req).await
        })
    };
    let pending = redeem(claim.clone());
    let (cmd, issue) = command(&mut h).await;
    let Command::GatewayClientIssue { name, machine, seal_key: to, public: true, by, limits } = issue else { panic!("expected a public key") };
    assert_eq!((name.as_str(), machine, &to), ("Lin", None, &browser));
    assert_eq!(by.as_ref(), Some(&ana));
    assert_eq!(limits.models, ["claude-*"]);
    assert_eq!(limits.daily_tokens, Some(5000));
    assert!(!limits.per_person);
    assert_eq!(exchange(json!({"token": token, "seal_key": key_pair().1})).await, StatusCode::CONFLICT, "only one claim in flight");

    let key = new_secret("rgk_");
    let issued = IssuedClient {
        client: GatewayClient { id: "gwc_guest".into(), name, created_by: by, public: true, limits, ..Default::default() },
        sealed: seal_with(&to, PUBLIC_KEY_CONTEXT, &key).unwrap(),
        key_hash: Some(hex::encode(Sha256::digest(&key))),
    };
    let guest = issued.client.clone();
    h.send(&DaemonFrame::Reply { id: cmd, result: Reply::GatewayClient(issued) }).await;
    let response = pending.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["url"], url);
    assert_eq!(body["limits"]["daily_tokens"], 5000);
    assert!(!body.to_string().contains(&key) && !body.to_string().contains(token) && body.get("client").is_none());
    let sealed: SealedSecret = serde_json::from_value(body["sealed"].clone()).unwrap();
    assert_eq!(open_with(&secret, PUBLIC_KEY_CONTEXT, &sealed).unwrap().as_slice(), key.as_bytes());
    assert!(open_with(&key_pair().0, PUBLIC_KEY_CONTEXT, &sealed).is_err());
    assert_eq!(exchange(claim).await, StatusCode::NOT_FOUND);
    assert_eq!(list().await[0]["client_id"], "gwc_guest");
    let addr = format!("127.0.0.1:{}", w.url.rsplit(':').next().unwrap()).parse().unwrap();
    let http = reqwest::Client::builder().resolve("gateway.localhost", addr).build().unwrap();
    let lookup = async || http.get(format!("http://gateway.localhost:{}/v1/connect", addr.port())).bearer_auth(&key).send().await.unwrap().status();
    assert_eq!(lookup().await, 200);
    // A guest's key pauses with its manager. On reconnect only bo's own key takes the
    // members' limits. The guest keeps their individual cap and model restrictions.
    reach.set_role("ana", &ana, &org, false);
    assert_eq!(lookup().await, 401);
    drop(h);
    let mut reporting = hello_with_keys(&ana, &bo);
    reporting.settings.as_mut().unwrap().gateway.as_mut().unwrap().clients[0] = guest;
    let mut h = connect(&w.url, &host_token, reporting).await;
    let (cmd, change) = next_command(&mut h).await;
    assert!(matches!(change, Command::GatewayClientLimits { client, .. } if client == "gwc_bo"));
    h.send(&DaemonFrame::Reply { id: cmd, result: Reply::Ok }).await;
    reach.set_role("ana", &ana, &org, true);
    assert_eq!(lookup().await, 200);
    let revoking = {
        let (w, path) = (w.clone(), format!("{LINKS}/{id}"));
        tokio::spawn(async move { w.req("DELETE", &path, None, &w.owner).await.0 })
    };
    let (cmd, revoke) = command(&mut h).await;
    assert!(matches!(revoke, Command::GatewayClientRevoke { client } if client == "gwc_guest"));
    assert_eq!(lookup().await, 401, "revoked before the daemon answers");
    h.send(&DaemonFrame::Reply { id: cmd, result: Reply::Ok }).await;
    assert_eq!(revoking.await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(list().await, json!([]));
    for value in [token, &key, &sealed.ct] {
        assert!(files_holding(w.a.dir.path(), value).is_empty());
    }
}

/// Expiry, leak detection and an explicit revoke stop a link, even while the daemon is making a key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_guest_link_never_hands_out_a_key() {
    const BASE: &str = "/v1/code/agents/acme/gateway";
    const LINKS: &str = "/v1/code/agents/acme/gateway/links";
    const CLAIM: &str = "/v1/code/agents/acme/gateway/links/claim";
    let w = Arc::new(world().await);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    w.req("PUT", BASE, Some(plan(&host, "http://gw.local:8790")), &w.owner).await;
    let until = code_sql::now_ms() + 3_600_000;
    let make = async || {
        let (s, made) = w.req("POST", LINKS, Some(json!({"name":"Alex", "limits":{"expires_at":until}, "enable_public":true})), &w.owner).await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(made["link"]["expires_at"], until);
        (made["link"]["id"].as_str().unwrap().to_string(), json!({"token": made["token"], "seal_key": agent_proto::seal::key_pair().1}))
    };
    let (id, expired) = make().await;
    assert_eq!(w.req("GET", BASE, None, &w.owner).await.1["public"]["on"], true);
    w.a.code.db.sql().execute("UPDATE agent_gateway_links SET expires_at = 1 WHERE id = ?", [id]).unwrap();
    assert_eq!(w.a.req("POST", CLAIM, Some(expired), None).await.0, StatusCode::NOT_FOUND);
    let (_, leaked) = make().await;
    assert!(w.a.code.revoke_leaked_gateway_link(leaked["token"].as_str().unwrap()).is_some());
    assert_eq!(w.a.req("POST", CLAIM, Some(leaked), None).await.0, StatusCode::NOT_FOUND);

    let (id, claim) = make().await;
    let pending = {
        let (w, body) = (w.clone(), claim.clone());
        tokio::spawn(async move { w.a.req("POST", CLAIM, Some(body), None).await })
    };
    let (cmd, issue) = command(&mut h).await;
    let Command::GatewayClientIssue { limits, by, .. } = issue else { panic!("expected a key") };
    assert_eq!(limits.expires_at, Some(until as u64));
    assert_eq!(w.req("DELETE", &format!("{LINKS}/{id}"), None, &w.owner).await.0, StatusCode::NO_CONTENT);
    let issued = IssuedClient {
        client: GatewayClient { id: "gwc_late".into(), public: true, limits, created_by: by, ..Default::default() },
        sealed: sealed_box("LATE"), key_hash: Some("a".repeat(64)),
    };
    h.send(&DaemonFrame::Reply { id: cmd, result: Reply::GatewayClient(issued) }).await;
    let (cmd, revoke) = command(&mut h).await;
    assert!(matches!(revoke, Command::GatewayClientRevoke { client } if client == "gwc_late"));
    h.send(&DaemonFrame::Reply { id: cmd, result: Reply::Ok }).await;
    let (s, body) = pending.await.unwrap();
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(body.get("sealed").is_none());
    assert_eq!(w.a.code.db.sql().query_row("SELECT count(*) FROM agent_gateway_keys WHERE client_id = 'gwc_late'", (), |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(w.a.req("POST", CLAIM, Some(claim), None).await.0, StatusCode::NOT_FOUND);

    // The person who shared it has to be a manager when the guest claims it too.
    let (ana, _, reach) = people(&w);
    let org = w.a.code.owner_or_404("acme").unwrap().id;
    reach.set_role("ana", &ana, &org, true);
    let (status, made) = as_person(&w.a, "ana", &ana, "POST", LINKS, Some(json!({"name":"Guest"}))).await;
    assert_eq!(status, StatusCode::CREATED);
    reach.leave("ana", &ana);
    let claim = json!({"token": made["token"], "seal_key": agent_proto::seal::key_pair().1});
    assert_eq!(w.a.req("POST", CLAIM, Some(claim), None).await.0, StatusCode::NOT_FOUND);
    let (_, old) = make().await;
    assert_eq!(w.req("DELETE", BASE, None, &w.owner).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.req("GET", LINKS, None, &w.owner).await.1, json!([]));
    assert_eq!(w.a.req("POST", CLAIM, Some(old), None).await.0, StatusCode::NOT_FOUND);
}

/// acme's people for "Your model access": ana and bo, members who don't manage it, by their roll
/// user id and their roll code owner.
#[derive(Default)]
struct People {
    by_user: std::sync::Mutex<std::collections::BTreeMap<String, code_control::Orgs>>,
    by_owner: std::sync::Mutex<std::collections::BTreeMap<String, code_control::Orgs>>,
}

impl People {
    fn set_role(&self, user: &str, id: &str, org: &str, manages: bool) {
        let access = code_control::OrgAccess { repos: Some(code_control::RepoPermission::Read), manages };
        let orgs = code_control::Orgs(Arc::new(std::collections::BTreeMap::from([(org.to_owned(), access)])));
        self.by_user.lock().unwrap().insert(format!("usr_{user}"), orgs.clone());
        self.by_owner.lock().unwrap().insert(id.to_owned(), orgs);
    }

    /// `user` (roll code owner `id`) is out of every org now.
    fn leave(&self, user: &str, id: &str) {
        self.by_user.lock().unwrap().remove(&format!("usr_{user}"));
        self.by_owner.lock().unwrap().remove(id);
    }
}

impl code_control::OrgReach for People {
    fn orgs(&self, user: &str) -> Result<code_control::Orgs, String> {
        Ok(self.by_user.lock().unwrap().get(user).cloned().unwrap_or_default())
    }
    fn orgs_of_owner(&self, code_owner: &str) -> Result<code_control::Orgs, String> {
        Ok(self.by_owner.lock().unwrap().get(code_owner).cloned().unwrap_or_default())
    }
    fn people(&self, _code_owner: &str, _all: bool, _limit: usize) -> Result<code_control::OrgPeople, String> {
        Ok(code_control::OrgPeople { count: 0, members: vec![] })
    }
}

/// ana and bo as acme's members (reading its repos, managing nothing): their roll code owners.
fn members(w: &World) -> (String, String) {
    let (ana, bo, _) = people(w);
    (ana, bo)
}

/// [`members`], and acme's people, to take them out of it.
fn people(w: &World) -> (String, String, Arc<People>) {
    let acme = w.a.code.owner_or_404("acme").unwrap().id;
    let reach = Arc::new(People::default());
    let mut ids = vec![];
    for name in ["ana", "bo"] {
        let id = w.a.code.create_user_owner(name, &name.to_uppercase()).unwrap().unwrap();
        reach.set_role(name, &id, &acme, false);
        ids.push(id);
    }
    w.a.code.set_org_reach(reach.clone());
    (ids[0].clone(), ids[1].clone(), reach)
}

/// A request as `user` (roll code owner `id`), signed in.
async fn as_person(a: &App, user: &str, id: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{user}"), handle: user.into(), admin: false, code_owner: Some(id.into()), fresh_until: 0, session: format!("ses_{user}") });
    let r = a.send(req).await;
    let s = r.status();
    let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (s, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// A gateway host whose hello reports ana's and bo's keys for the public address.
fn hello_with_keys(ana: &str, bo: &str) -> MachineInfo {
    let mut v = serde_json::to_value(hello_hosting(1)).unwrap();
    v["settings"]["gateway"]["clients"] = json!([
        { "id": "gwc_ana", "name": "ana's laptop", "created_at": 1, "public": true, "last4": "AAAA", "created_by": ana },
        { "id": "gwc_bo", "name": "bo's desktop", "created_at": 1, "public": true, "last4": "BBBB", "created_by": bo },
    ]);
    serde_json::from_value(v).unwrap()
}

/// The host's `gateway.status`: ana's Claude and bo's ChatGPT, both keys seen.
fn status_of(ana: &str, bo: &str) -> Reply {
    Reply::GatewayStatus(
        serde_json::from_value(json!({
            "run": { "state": "running", "addresses": [], "since": 1 },
            "upstreams": [],
            "clients_seen": [{ "client": "gwc_ana", "at": 5 }, { "client": "gwc_bo", "at": 6 }],
            "accounts": [
                { "id": "gwa_ana", "provider": "claude", "email": "ana@acme.dev", "state": "ready", "created_at": 1, "added_by": ana },
                { "id": "gwa_bo", "provider": "codex", "email": "bo@secret.dev", "label": "Pro", "state": "ready", "created_at": 1, "added_by": bo },
            ],
        }))
        .unwrap(),
    )
}

/// Answers the host's `gateway.status` with [`status_of`].
async fn answer_status(h: &mut Daemon, ana: &str, bo: &str) {
    let (id, c) = next_command(h).await;
    assert!(matches!(c, Command::GatewayStatus {}), "not gateway.status: {c:?}");
    h.send(&DaemonFrame::Reply { id, result: status_of(ana, bo) }).await;
}

/// "Your model access" (docs/code/gateway.md): a member changes only what they connected. Each
/// check reads the host's own answer: bo can't remove or see ana's account or sign-in; ana
/// removes hers, bo pauses his, and the owner (who manages the gateway) removes anyone's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_changes_only_the_accounts_they_connected() {
    let w = Arc::new(world().await);
    let (ana, bo) = members(&w);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello_with_keys(&ana, &bo)).await;
    assert_eq!(w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    let base = "/v1/code/agents/acme/gateway";
    let person = |user: &'static str, id: &str, method: &'static str, path: String, body: Option<Value>| {
        let (w, id) = (w.clone(), id.to_string());
        tokio::spawn(async move { as_person(&w.a, user, &id, method, &path, body).await })
    };

    // bo, on ana's account: refused once the host says whose it is, and nothing else goes out.
    let pending = person("bo", &bo, "DELETE", format!("{base}/accounts/gwa_ana"), None);
    answer_status(&mut h, &ana, &bo).await;
    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let pending = person("bo", &bo, "PATCH", format!("{base}/accounts/gwa_ana"), Some(json!({ "paused": true })));
    answer_status(&mut h, &ana, &bo).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::FORBIDDEN);
    // …and on ana's sign-in: it isn't there for him.
    let pending = person("bo", &bo, "POST", format!("{base}/signins/gws_1/finish"), Some(json!({ "sealed": sealed_box("PASTE") })));
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewaySigninStatus { id: "gws_1".into() });
    let st = json!({ "id": "gws_1", "state": "waiting", "added_by": ana });
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewaySigninStatus(serde_json::from_value(st).unwrap()) }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::NOT_FOUND);

    // A sign-in bo starts is his, whatever the body says.
    let pending = person("bo", &bo, "POST", format!("{base}/signins"), Some(json!({ "provider": "claude", "added_by": ana })));
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    let Command::GatewaySigninStart { added_by, .. } = c else { panic!("not gateway.signin.start: {c:?}") };
    assert_eq!(added_by.as_deref(), Some(bo.as_str()));
    let started = json!({ "id": "gws_2", "provider": "claude", "flow": "browser", "url": "https://claude.ai/oauth", "expires_at": 9 });
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewaySignin(serde_json::from_value(started).unwrap()) }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);

    // ana removes hers; bo pauses his.
    let pending = person("ana", &ana, "DELETE", format!("{base}/accounts/gwa_ana"), None);
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayAccountRemove { account: "gwa_ana".into() });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::NO_CONTENT);
    let pending = person("bo", &bo, "PATCH", format!("{base}/accounts/gwa_bo"), Some(json!({ "paused": true })));
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayAccountPause { account: "gwa_bo".into(), paused: true });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (s, v) = pending.await.unwrap();
    assert_eq!((s, v["state"].as_str()), (StatusCode::OK, Some("paused")), "{v}");

    // The owner manages the gateway: anyone's.
    let pending = {
        let w = w.clone();
        tokio::spawn(async move { w.req("DELETE", "/v1/code/agents/acme/gateway/accounts/gwa_bo", None, &w.owner).await })
    };
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayAccountRemove { account: "gwa_bo".into() });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::NO_CONTENT);
    // An agent's token isn't a person.
    assert_eq!(w.req("GET", &format!("{base}/me"), None, &w.agent).await.0, StatusCode::FORBIDDEN);
}

/// "Your model access": a member's page has their accounts, keys and usage in full, and of
/// everyone else only totals and each account's provider and state: never another person's
/// email, key or usage. What they used is asked of the host narrowed to their own keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_page_shows_others_only_as_totals() {
    let w = Arc::new(world().await);
    let (ana, bo) = members(&w);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello_with_keys(&ana, &bo)).await;
    assert_eq!(w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    let pending = {
        let (w, ana) = (w.clone(), ana.clone());
        tokio::spawn(async move { as_person(&w.a, "ana", &ana, "GET", "/v1/code/agents/acme/gateway/me", None).await })
    };
    answer_status(&mut h, &ana, &bo).await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let row = |key: &str, tokens: u64, cost: u64| json!({ "at": now, "key": key, "requests": 2, "errors": 0, "input_tokens": tokens, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0, "cost_micros": cost });
    let mut narrowed = vec![];
    for _ in 0..4 {
        let (id, c) = next_command(&mut h).await;
        let Command::GatewayUsage { from, to, by, clients, .. } = c else { panic!("not gateway.usage: {c:?}") };
        let rows = match (by, clients.is_empty()) {
            (agent_proto::UsageBy::Client, true) => vec![row("gwc_ana", 100, 0), row("gwc_bo", 300, 0)],
            (agent_proto::UsageBy::Account, true) => vec![row("gwa_ana", 100, 0), row("gwa_bo", 300, 0)],
            (agent_proto::UsageBy::Model, false) => vec![row("claude-sonnet-4-5", 100, 0)],
            (agent_proto::UsageBy::Account, false) => vec![row("gwa_ana", 90, 0), row("", 10, 7)],
            other => panic!("not asked: {other:?}"),
        };
        if !clients.is_empty() {
            narrowed.push(clients);
        }
        let report = json!({ "by": by, "bucket": "day", "from": from, "to": to, "rows": rows });
        h.send(&DaemonFrame::Reply { id, result: Reply::GatewayUsage(serde_json::from_value(report).unwrap()) }).await;
    }
    assert_eq!(narrowed, vec![vec!["gwc_ana".to_string()]; 2], "what she used is asked of her keys only");
    let (s, me) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{me}");
    assert_eq!((me["role"].as_str(), me["manages"].as_bool(), me["person"].as_str()), (Some("member"), Some(false), Some(ana.as_str())), "{me}");
    assert_eq!(me["accounts"].as_array().map(|a| a.iter().map(|a| a["email"].as_str().unwrap()).collect::<Vec<_>>()), Some(vec!["ana@acme.dev"]));
    assert_eq!(me["others"], json!([{ "provider": "codex", "state": "ready" }]), "another's account: its provider and state");
    assert_eq!(me["keys"].as_array().map(|k| k.iter().map(|k| k["id"].as_str().unwrap()).collect::<Vec<_>>()), Some(vec!["gwc_ana"]));
    assert_eq!(me["keys_seen"], json!([{ "client": "gwc_ana", "at": 5 }]));
    let u = &me["usage"];
    assert_eq!((u["tokens"].as_u64(), u["everyone_tokens"].as_u64(), u["requests"].as_u64()), (Some(100), Some(400), Some(2)), "{u}");
    assert_eq!((u["api_key_cost_micros"].as_u64(), u["models"][0]["key"].as_str()), (Some(7), Some("claude-sonnet-4-5")), "{u}");
    let page = me.to_string();
    for theirs in ["bo@secret.dev", "gwa_bo", "gwc_bo", "BBBB", &bo, "Pro"] {
        assert!(!page.contains(theirs), "{theirs} is bo's: {page}");
    }
}

/// The host's answer to `gateway.client.issue`: a client and a key of its own, its hash for the
/// relay. The key.
async fn answer_issue(h: &mut Daemon, id: String, n: usize) -> String {
    let key = roll_auth::credentials::new_secret("rgk_");
    let hash = { use roll_crypto::sha2::Digest; hex::encode(roll_crypto::sha2::Sha256::digest(key.as_bytes())) };
    let client = GatewayClient { id: format!("gwc_{n:016x}"), name: format!("key {n}"), public: true, ..Default::default() };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(IssuedClient { client, sealed: sealed_box("K"), key_hash: Some(hash) }) }).await;
    key
}

/// Members' limits (docs/code/gateway.md): limits a member sends are refused; whoever manages the
/// gateway sets the members' limits, every member's key on the host takes them (the daily budget
/// being the person's), a plan saved without them keeps them, and a member's new key gets them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_keys_take_the_members_limits() {
    let w = Arc::new(world().await);
    let (ana, bo) = members(&w);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello_with_keys(&ana, &bo)).await;
    let base = "/v1/code/agents/acme/gateway";
    assert_eq!(w.req("PUT", base, Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    let mine = json!({ "name": "laptop", "seal_key": seal_key(9), "limits": { "daily_tokens": 1_000_000_000u64 } });
    let (s, v) = as_person(&w.a, "ana", &ana, "POST", &format!("{base}/keys"), Some(mine)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");

    let mut set = plan(&host, "http://gw.tailnet:8790");
    set["member_limits"] = json!({ "models": ["claude-*"], "daily_tokens": 5000 });
    let (s, v) = w.req("PUT", base, Some(set), &w.owner).await;
    assert_eq!((s, &v["member_limits"]), (StatusCode::OK, &json!({ "models": ["claude-*"], "daily_tokens": 5000 })), "{v}");
    let theirs = agent_proto::KeyLimits { models: vec!["claude-*".into()], daily_tokens: Some(5000), per_person: true, ..Default::default() };
    let mut changed = vec![];
    for _ in 0..2 {
        let (id, c) = next_command(&mut h).await;
        let Command::GatewayClientLimits { client, name: None, limits } = c else { panic!("not gateway.client.limits: {c:?}") };
        assert_eq!(limits, theirs, "{client}");
        changed.push(client);
        h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    }
    changed.sort();
    assert_eq!(changed, ["gwc_ana", "gwc_bo"]);
    let (_, v) = w.req("PUT", base, Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await;
    assert_eq!(v["member_limits"]["daily_tokens"], 5000, "kept: {v}");

    let pending = {
        let (w, ana) = (w.clone(), ana.clone());
        tokio::spawn(async move { as_person(&w.a, "ana", &ana, "POST", "/v1/code/agents/acme/gateway/keys", Some(json!({ "name": "laptop", "seal_key": seal_key(9) }))).await })
    };
    let (id, c) = next_command(&mut h).await;
    let Command::GatewayClientIssue { limits, by, .. } = c else { panic!("not gateway.client.issue: {c:?}") };
    assert_eq!((limits, by), (theirs, Some(ana.clone())));
    answer_issue(&mut h, id, 1).await;
    let (s, v) = pending.await.unwrap();
    assert_eq!(s, StatusCode::OK, "{v}");
}

/// A member's key works only while they're in the org, asked on every request: once they're out,
/// the public address answers it as it answers a key it doesn't know.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_key_stops_at_the_public_address_once_they_leave() {
    let w = Arc::new(world().await);
    let (ana, _, reach) = people(&w);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    let base = "/v1/code/agents/acme/gateway";
    assert_eq!(w.req("PUT", base, Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    let (s, v) = w.req("PUT", &format!("{base}/public"), Some(json!({ "on": true })), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let slug = v["public"]["slug"].as_str().unwrap().to_string();
    let pending = {
        let (w, ana) = (w.clone(), ana.clone());
        tokio::spawn(async move { as_person(&w.a, "ana", &ana, "POST", "/v1/code/agents/acme/gateway/keys", Some(json!({ "name": "laptop", "seal_key": seal_key(9) }))).await })
    };
    let (id, _) = next_command(&mut h).await;
    let key = answer_issue(&mut h, id, 1).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);

    let port = w.url.rsplit(':').next().unwrap().to_string();
    let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let http = reqwest::Client::builder().resolve(&format!("{slug}.gateway.localhost"), addr).resolve("gateway.localhost", addr).build().unwrap();
    let connect = || http.get(format!("http://gateway.localhost:{port}/v1/connect")).bearer_auth(&key).send();
    assert_eq!(connect().await.unwrap().status(), 200);

    reach.leave("ana", &ana);
    assert_eq!(connect().await.unwrap().status(), 401);
    let r = http.post(format!("http://{slug}.gateway.localhost:{port}/v1/messages")).bearer_auth(&key).body(r#"{"model":"claude-haiku-4-5"}"#).send().await.unwrap();
    assert_eq!(r.status(), 401, "refused at the relay: nothing reaches the host");
}

/// Leaving the org (docs/code/gateway.md, "Leaving"): the accounts someone connected are paused on
/// the gateway's machine, as it next connects when it's away. Out of the org, they still resume,
/// pause or remove an account they connected, and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn someone_who_left_still_stops_their_account_and_leaving_pauses_it() {
    let w = Arc::new(world().await);
    let (ana, bo, reach) = people(&w);
    let acme = w.a.code.owner_or_404("acme").unwrap().id;
    let reporting = || {
        let mut v = serde_json::to_value(hello_with_keys(&ana, &bo)).unwrap();
        let Reply::GatewayStatus(st) = status_of(&ana, &bo) else { unreachable!() };
        v["settings"]["gateway"]["accounts"] = serde_json::to_value(st.accounts).unwrap();
        serde_json::from_value::<MachineInfo>(v).unwrap()
    };
    let (host, host_token) = w.machine("studio").await;
    let h = connect(&w.url, &host_token, reporting()).await;
    let base = "/v1/code/agents/acme/gateway";
    assert_eq!(w.req("PUT", base, Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);

    // bo leaves while the gateway's machine is away.
    drop(h);
    for _ in 0..500 {
        if !w.a.code.agents.online(&host) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    reach.leave("bo", &bo);
    w.a.code.gateway_person_left(&acme, &bo).unwrap();

    // It's back: his account is paused, ana's isn't.
    let mut h = connect(&w.url, &host_token, reporting()).await;
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayAccountPause { account: "gwa_bo".into(), paused: true });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;

    let person = |method: &'static str, path: String, body: Option<Value>| {
        let (w, bo) = (w.clone(), bo.clone());
        tokio::spawn(async move { as_person(&w.a, "bo", &bo, method, &path, body).await })
    };
    // His own: resumed, then removed.
    let pending = person("PATCH", format!("{base}/accounts/gwa_bo"), Some(json!({ "paused": false })));
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayAccountPause { account: "gwa_bo".into(), paused: false });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::OK);
    // Not ana's, and nothing goes to the host for it.
    assert_eq!(person("PATCH", format!("{base}/accounts/gwa_ana"), Some(json!({ "paused": true }))).await.unwrap().0, StatusCode::NOT_FOUND);
    let pending = person("DELETE", format!("{base}/accounts/gwa_bo"), None);
    answer_status(&mut h, &ana, &bo).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayAccountRemove { account: "gwa_bo".into() });
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(pending.await.unwrap().0, StatusCode::NO_CONTENT);
    // Nothing else of the gateway is his now.
    assert_eq!(person("GET", format!("{base}/me"), None).await.unwrap().0, StatusCode::FORBIDDEN);
    assert_eq!(person("POST", format!("{base}/signins"), Some(json!({ "provider": "claude" }))).await.unwrap().0, StatusCode::FORBIDDEN);
}

/// A person's cap on keys holds for keys asked for side by side: each takes a place in the write
/// that counts them, so no more than the cap ever reach the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_made_side_by_side_stay_under_a_persons_cap() {
    let w = Arc::new(world().await);
    let (ana, _) = members(&w);
    let (host, host_token) = w.machine("studio").await;
    let mut h = connect(&w.url, &host_token, hello(1)).await;
    assert_eq!(w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan(&host, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    let issued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let answering = {
        let issued = issued.clone();
        tokio::spawn(async move {
            loop {
                let (id, c) = next_command(&mut h).await;
                assert!(matches!(c, Command::GatewayClientIssue { .. }), "not gateway.client.issue: {c:?}");
                let n = issued.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                answer_issue(&mut h, id, n).await;
            }
        })
    };
    let cap = agent_proto::gateway_limits::PERSON_KEYS;
    let mut asks = tokio::task::JoinSet::new();
    for n in 0..cap + 4 {
        let (w, ana) = (w.clone(), ana.clone());
        asks.spawn(async move { as_person(&w.a, "ana", &ana, "POST", "/v1/code/agents/acme/gateway/keys", Some(json!({ "name": format!("k{n}"), "seal_key": seal_key(9) }))).await });
    }
    let mut made = 0;
    while let Some(r) = asks.join_next().await {
        let (s, v) = r.unwrap();
        match s {
            StatusCode::OK => made += 1,
            StatusCode::CONFLICT => {}
            other => panic!("{other}: {v}"),
        }
    }
    answering.abort();
    assert_eq!((made, issued.load(std::sync::atomic::Ordering::SeqCst)), (cap, cap));
}

/// Whose the test's owners are, and nobody's mail.
struct Acme(String);

impl code_control::agents::sandbox::Namespaces for Acme {
    fn owner(&self, owner_id: &str) -> Result<String, String> {
        Ok(if owner_id == self.0 { "org_acme" } else { "usr_ana" }.into())
    }
    fn project(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn roll_own(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

struct Mail(std::sync::Mutex<Vec<(String, String)>>);

#[async_trait::async_trait]
impl roll_notify::People for Mail {
    fn org_id(&self, _: &str) -> Result<Option<String>, String> {
        Ok(Some("org_acme".into()))
    }
    fn accounts_of(&self, _: &str) -> Result<Vec<roll_notify::Mine>, String> {
        Ok(vec![])
    }
    fn of(&self, _: &str) -> Result<Vec<roll_notify::Person>, String> {
        Ok(["usr_ana", "usr_bo"].map(|u| roll_notify::Person { user: u.into(), admin: false }).to_vec())
    }
    fn mail_on(&self) -> bool {
        true
    }
    async fn mail(&self, user: &str, subject: &str, _: &str, _: Option<&str>) -> Result<(), String> {
        self.0.lock().unwrap().push((user.into(), subject.into()));
        Ok(())
    }
}

/// An account signed out on the gateway's machine reaches whoever connected it, once; signed in
/// again, or the gateway gone, it's over (docs/notifications.md).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_out_account_reaches_whoever_connected_it() {
    let w = Arc::new(world().await);
    let acme = w.a.code.owner_or_404("acme").unwrap().id;
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_sqlite(&dir.path().join("notify.db"), code_sql::SqliteOptions::default()).unwrap();
    let keys = roll_keyring::DeploymentKeys::new("k".repeat(32).into(), None, None).unwrap();
    let mail = Arc::new(Mail(Default::default()));
    let cfg = roll_notify::Config { web_url: "https://roll.test".into(), api_url: None, on_call: Default::default(), allow_private: false };
    let n = roll_notify::Notify::open(db, cfg, roll_notify::Sealer::new(&keys), mail.clone(), Arc::new(roll_notify::Alone)).unwrap();
    w.a.code.set_sandbox_billing(Arc::new(Acme(acme)), None);
    w.a.code.set_notify(n.clone());

    let (host, token) = w.machine("studio").await;
    let hosting = |state: &str| -> MachineInfo {
        let mut v = serde_json::to_value(hello_hosting(1)).unwrap();
        v["settings"]["gateway"]["accounts"] = json!([
            { "id": "gwa_1", "provider": "claude", "email": "ana@acme.dev", "state": state, "created_at": 1, "added_by": "own_ana" },
            { "id": "gwa_2", "provider": "claude", "state": "ready", "created_at": 1 },
        ]);
        serde_json::from_value(v).unwrap()
    };
    let mut h = connect(&w.url, &token, hosting("ready")).await;
    let base = "/v1/code/agents/acme/gateway";
    let (s, v) = w.req("PUT", base, Some(plan(&host, "http://studio.tail.ts.net:8790")), &w.owner).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let open = || {
        let v = n.view("org_acme", None).unwrap();
        v["problems"].as_array().unwrap().iter().filter(|p| p["closed_at"].is_null()).map(|p| p["topic"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let until = |want: Vec<&'static str>| {
        let open = &open;
        async move {
            let from = std::time::Instant::now();
            while open() != want {
                assert!(from.elapsed() < std::time::Duration::from_secs(10), "{:?} isn't {want:?}", open());
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    let say = |state: &str| DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info: hosting(state) };
    h.send(&say("signed_out")).await;
    until(vec!["gateway.signed_out"]).await;
    n.pass().await;
    assert_eq!(*mail.0.lock().unwrap(), [("usr_ana".to_string(), "[roll] A Claude account needs a new sign-in".to_string())]);
    h.send(&say("ready")).await;
    until(vec![]).await;
    h.send(&say("signed_out")).await;
    until(vec!["gateway.signed_out"]).await;
    let (s, v) = w.req("DELETE", base, None, &w.owner).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    until(vec![]).await;
}

/// docs/code/gateway.md, "In an organization": an org's sandbox joins the gateway of the person who
/// uses theirs in it as it connects: a key from the person's machine, sealed to the sandbox, at the
/// gateway's address. That key is taken there though the address is off for the person's own keys,
/// and refused the moment they stop sharing, whoever holds it; then the sandbox forgets its endpoint,
/// as it next connects when it was away. An org's own gateway wins over anyone's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orgs_sandbox_runs_on_the_gateway_of_who_runs_it() {
    let w = world().await;
    let (ana, _, reach) = people(&w);
    let acme = w.a.code.owner_or_404("acme").unwrap().id;
    reach.set_role("ana", &ana, &acme, true);
    let (s, v) = w.a.req("POST", "/v1/code/agents/ana/machines", Some(json!({ "name": "studio" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (host, host_token) = (v["machine"]["id"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string());
    let mut h = connect(&w.url, &host_token, hello_hosting(1)).await;
    let (base, share) = ("/v1/code/agents/ana/gateway", "/v1/code/agents/ana/gateway/shares/acme");
    let as_ana = async |method: &str, path: &str, body: Option<Value>| as_person(&w.a, "ana", &ana, method, path, body).await;
    assert_eq!(as_ana("PUT", share, Some(json!({}))).await.0, StatusCode::NOT_FOUND, "nothing to share yet");
    assert_eq!(as_ana("PUT", base, Some(plan(&host, "http://gw.tailnet:8790"))).await.0, StatusCode::OK);
    assert_eq!(as_ana("PUT", share, Some(json!({}))).await.0, StatusCode::OK);

    let (sandbox, token) = w.machine("build-1").await;
    let info = json!({ "size": "small", "status": "running" });
    w.a.code.db.sql().execute("UPDATE agent_machines SET sandbox = ? WHERE id = ?", code_sql::params![info.to_string(), sandbox]).unwrap();
    let mut b = connect(&w.url, &token, hello(3)).await;
    let (id, c) = command(&mut h).await;
    let Command::GatewayClientIssue { name, machine: None, seal_key: to, public: false, .. } = c else { panic!("not the sandbox's key: {c:?}") };
    assert_eq!((name.as_str(), to), ("build-1 (acme)", seal_key(3)));
    let key = roll_auth::credentials::new_secret("rgk_");
    let hash = { use roll_crypto::sha2::Digest; hex::encode(roll_crypto::sha2::Sha256::digest(key.as_bytes())) };
    let client = GatewayClient { id: "gwc_00000000000000c1".into(), name, ..Default::default() };
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayClient(IssuedClient { client, sealed: sealed_box("SHARED"), key_hash: Some(hash) }) }).await;
    let (id, c) = command(&mut b).await;
    let Command::EndpointSet { endpoint, key: sent } = c else { panic!("not endpoint.set: {c:?}") };
    let host_name = endpoint.base_url.strip_prefix("http://").unwrap().to_string();
    assert!(host_name.starts_with("ana-") && host_name.ends_with(".gateway.localhost"), "{endpoint:?}");
    assert_eq!(sent, KeyChange::Set { sealed: sealed_box("SHARED") });
    b.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (_, v) = as_ana("GET", "/v1/code/agents/ana/gateway/shares", None).await;
        if v["shares"][0]["machines"][0]["joined"] == true {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{v}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Its key at the address, which ana never turned on for their own.
    let port = w.url.rsplit(':').next().unwrap().to_string();
    let http = reqwest::Client::builder().resolve(&host_name, format!("127.0.0.1:{port}").parse().unwrap()).build().unwrap();
    let ask = || http.post(format!("http://{host_name}:{port}/v1/messages")).bearer_auth(&key).body("{}").send();
    let call = tokio::spawn(ask());
    let stream = match h.recv_any().await {
        Err(TunnelFrame::Open { stream, .. }) => stream,
        other => panic!("expected the stream's open, got {other:?}"),
    };
    h.send_tunnel(&TunnelFrame::Opened { stream }).await;
    read_request(&mut h, stream).await;
    h.send_tunnel(&TunnelFrame::Data { stream, bytes: b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}".to_vec() }).await;
    assert_eq!(call.await.unwrap().unwrap().status(), 200);

    // Off while the sandbox is away: the key is refused at once, and it forgets its endpoint as it
    // comes back.
    drop(b);
    assert_eq!(as_ana("DELETE", share, None).await.0, StatusCode::NO_CONTENT);
    assert_ne!(ask().await.unwrap().status(), 200);
    let (id, c) = next_command(&mut h).await;
    assert!(matches!(&c, Command::GatewayClientRevoke { client } if client == "gwc_00000000000000c1"), "{c:?}");
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let mut b = connect(&w.url, &token, hello(3)).await;
    let (id, c) = next_command(&mut b).await;
    assert!(matches!(&c, Command::EndpointRemove { endpoint } if endpoint == "roll-gateway"), "{c:?}");
    b.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;

    // acme's own gateway: ana's isn't used beside it.
    let (own, _) = w.machine("own").await;
    assert_eq!(w.req("PUT", "/v1/code/agents/acme/gateway", Some(plan(&own, "http://gw.tailnet:8790")), &w.owner).await.0, StatusCode::OK);
    assert_eq!(as_ana("PUT", share, Some(json!({}))).await.0, StatusCode::CONFLICT);
}

/// docs/code/gateway.md, "To an organization": a person moves their gateway to an org they run, onto
/// one of its machines. Nobody else may, nor onto a machine of their own or beside a gateway the org
/// has. It goes sealed from machine to machine; then the org has the plan, the same address and the
/// keys made for it, its sandbox that was on the share joins as its own, the person's machine and
/// the old host forget it, and the person has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_gateway_moves_to_an_org_they_run() {
    let w = Arc::new(world().await);
    let (ana, _, reach) = people(&w);
    let acme = w.a.code.owner_or_404("acme").unwrap().id;
    let anas = async |name: &str| {
        let (s, v) = w.a.req("POST", "/v1/code/agents/ana/machines", Some(json!({ "name": name })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        (v["machine"]["id"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string())
    };
    let ((old, old_token), (laptop, laptop_token)) = (anas("studio").await, anas("laptop").await);
    let (new, new_token) = w.machine("box").await;
    let (sandbox, sandbox_token) = w.machine("build-1").await;
    let db = w.a.code.db.sql();
    db.execute("UPDATE agent_machines SET sandbox = ? WHERE id = ?", code_sql::params![json!({ "size": "small", "status": "running" }).to_string(), sandbox]).unwrap();
    let mut h = connect(&w.url, &old_token, hello_hosting(1)).await;
    let mut n = connect(&w.url, &new_token, hello(2)).await;
    let mut l = connect(&w.url, &laptop_token, hello(3)).await;
    let as_ana = {
        let (w, ana) = (w.clone(), ana.clone());
        move |method: &'static str, path: &'static str, body: Option<Value>| {
            let (w, ana) = (w.clone(), ana.clone());
            async move { as_person(&w.a, "ana", &ana, method, path, body).await }
        }
    };
    let (base, path) = ("/v1/code/agents/ana/gateway", "/v1/code/agents/ana/gateway/move");
    assert_eq!(as_ana("PUT", base, Some(plan(&old, "http://gw.tailnet:8790"))).await.0, StatusCode::OK);
    let issued = |id: &str, tag: &str| Reply::GatewayClient(IssuedClient { client: GatewayClient { id: id.into(), ..Default::default() }, sealed: sealed_box(tag), key_hash: Some(format!("{:0>64}", id.trim_start_matches("gwc_"))) });

    // The laptop's on it, and so is acme's sandbox, through a share; and a tool has a key of ana's.
    let joining = tokio::spawn(as_ana("POST", "/v1/code/agents/ana/gateway/members", Some(json!({ "machine": laptop }))));
    let (id, _) = next_command(&mut h).await;
    h.send(&DaemonFrame::Reply { id, result: issued("gwc_00000000000000a1", "LAPTOP") }).await;
    let (id, _) = next_command(&mut l).await;
    l.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(joining.await.unwrap().0, StatusCode::OK);
    let (s, v) = as_ana("PUT", "/v1/code/agents/ana/gateway/public", Some(json!({ "on": true }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let slug = v["public"]["slug"].as_str().unwrap().to_string();
    let key = roll_auth::credentials::new_secret("rgk_");
    let hash = { use roll_crypto::sha2::Digest; hex::encode(roll_crypto::sha2::Sha256::digest(key.as_bytes())) };
    db.execute("INSERT INTO agent_gateway_keys (key_hash, owner_id, client_id, name, public, created_at, created_by) VALUES (?, ?, 'gwc_tool', 'Cursor', 1, 1, ?)", code_sql::params![hash, ana, ana]).unwrap();
    let to = json!({ "to": new, "org": "acme" });
    assert_eq!(as_ana("POST", path, Some(to.clone())).await.0, StatusCode::FORBIDDEN, "ana doesn't run acme");
    reach.set_role("ana", &ana, &acme, true);
    let mut b = connect(&w.url, &sandbox_token, hello(4)).await;
    assert_eq!(as_ana("PUT", "/v1/code/agents/ana/gateway/shares/acme", Some(json!({}))).await.0, StatusCode::OK);
    let (id, _) = next_command(&mut h).await;
    h.send(&DaemonFrame::Reply { id, result: issued("gwc_00000000000000b1", "SHARED") }).await;
    let (id, _) = next_command(&mut b).await;
    b.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while as_ana("GET", "/v1/code/agents/ana/gateway/shares", None).await.1["shares"][0]["machines"][0]["joined"] != true {
        assert!(tokio::time::Instant::now() < deadline, "the sandbox never joined");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    assert_eq!(as_ana("POST", path, Some(json!({ "to": laptop, "org": "acme" }))).await.0, StatusCode::NOT_FOUND, "not acme's machine");
    assert_eq!(w.req("POST", "/v1/code/agents/acme/gateway/move", Some(to.clone()), &w.owner).await.0, StatusCode::BAD_REQUEST, "only a person's");

    // acme's machine refuses it: nothing changed, on either side.
    let moving = tokio::spawn(as_ana("POST", path, Some(to.clone())));
    let (id, c) = next_command(&mut h).await;
    assert!(matches!(&c, Command::GatewayExport { seal_key: k, .. } if *k == seal_key(2)), "{c:?}");
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayExported { sealed: sealed_box("TRY") } }).await;
    let (id, _) = next_command(&mut n).await;
    let no = agent_proto::ReplyError { code: agent_proto::ErrorCode::Invalid, message: "no".into() };
    n.send(&DaemonFrame::Reply { id, result: Reply::Error(no) }).await;
    let (id, c) = next_command(&mut n).await;
    assert_eq!(c, Command::GatewayRemove {});
    n.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    assert_eq!(moving.await.unwrap().0, StatusCode::BAD_REQUEST);
    assert_eq!(as_ana("GET", base, None).await.1["host"].as_str(), Some(old.as_str()));
    assert_eq!(w.req("GET", "/v1/code/agents/acme/gateway", None, &w.owner).await.1, Value::Null);

    let moving = tokio::spawn(as_ana("POST", path, Some(to.clone())));
    let (id, _) = next_command(&mut h).await;
    h.send(&DaemonFrame::Reply { id, result: Reply::GatewayExported { sealed: sealed_box("MOVE") } }).await;
    let (id, c) = next_command(&mut n).await;
    assert!(matches!(&c, Command::GatewayImport { sealed, .. } if *sealed == sealed_box("MOVE")), "{c:?}");
    n.send(&DaemonFrame::Reply { id, result: Reply::GatewayImported(agent_proto::GatewayImported { accounts: 1, keys: 1, left: vec![] }) }).await;
    let (id, c) = next_command(&mut l).await;
    assert!(matches!(&c, Command::EndpointRemove { endpoint } if endpoint == "roll-gateway"), "ana's laptop is off it: {c:?}");
    l.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (id, c) = next_command(&mut b).await;
    assert!(matches!(&c, Command::ForwardListen { target: TunnelTarget::Gateway, .. }), "acme's sandbox joins acme's: {c:?}");
    b.send(&DaemonFrame::Reply { id, result: Reply::Forward(ForwardInfo { forward: "roll-gateway".into(), target: TunnelTarget::Gateway, port: 41875, endpoint: Some("roll-gateway".into()) }) }).await;
    let (id, c) = next_command(&mut n).await;
    assert!(matches!(&c, Command::GatewayClientIssue { machine: Some(m), seal_key: k, .. } if m.0 == sandbox && *k == seal_key(4)), "{c:?}");
    n.send(&DaemonFrame::Reply { id, result: issued("gwc_00000000000000c1", "OWN") }).await;
    let (id, c) = next_command(&mut b).await;
    assert!(matches!(&c, Command::EndpointSet { endpoint, .. } if endpoint.base_url == "http://127.0.0.1:41875"), "{c:?}");
    b.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (id, c) = next_command(&mut h).await;
    assert_eq!(c, Command::GatewayRemove {});
    h.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    let (s, v) = moving.await.unwrap();
    assert_eq!((s, v["plan"]["host"].as_str(), v["wiped"].as_bool()), (StatusCode::OK, Some(new.as_str()), Some(true)), "{v}");

    assert_eq!(as_ana("GET", base, None).await.1, Value::Null, "ana has none now");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (_, p) = w.req("GET", "/v1/code/agents/acme/gateway", None, &w.owner).await;
        assert_eq!((p["public"]["slug"].as_str(), p["public"]["on"].as_bool()), (Some(slug.as_str()), Some(true)), "{p}");
        if p["members"][0]["client"] == "gwc_00000000000000c1" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{p}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // The tool's key, at the same address, on acme's machine.
    let host_name = format!("{slug}.gateway.localhost");
    let port = w.url.rsplit(':').next().unwrap().to_string();
    let http = reqwest::Client::builder().resolve(&host_name, format!("127.0.0.1:{port}").parse().unwrap()).build().unwrap();
    let call = tokio::spawn(http.post(format!("http://{host_name}:{port}/v1/messages")).bearer_auth(&key).body("{}").send());
    let stream = match n.recv_any().await {
        Err(TunnelFrame::Open { stream, .. }) => stream,
        other => panic!("expected the stream's open, got {other:?}"),
    };
    n.send_tunnel(&TunnelFrame::Opened { stream }).await;
    read_request(&mut n, stream).await;
    n.send_tunnel(&TunnelFrame::Data { stream, bytes: b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}".to_vec() }).await;
    assert_eq!(call.await.unwrap().unwrap().status(), 200);

    assert_eq!(files_holding(w.a.dir.path(), &format!("MOVE{}", "C".repeat(48))), Vec::<std::path::PathBuf>::new());
}
