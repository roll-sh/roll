//! Chat ops end to end against mock Slack and Discord APIs (docs/code/chatops.md): signed
//! requests (and refused ones), replays recorded once, the OAuth install with a sealed token,
//! who may drive roll from a workspace, `/roll` into the automation inbox, and the live status
//! flow: a status message and a request card posted for an agent thread (a scripted daemon's),
//! the card's button answering the request through `request.respond`, a thread reply steering
//! the agent, and the status finishing with the change's link.

mod common;

use agent_proto::automation::{AutomationId, AutomationRunId, Step};
use agent_proto::{DaemonFrame, Entity, RelayFrame, Reply, Stamped};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, Uri};
use code_control::agents::automations::{OwnerRef, StepContext, StepOutcome};
use code_control::chatops::{self, DiscordConfig, SlackConfig};
use common::daemon::Daemon;
use common::{App, app_with};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const ADMIN: &str = "admin-secret";
const SIGNING: &str = "8f742231b10e8888abcd99yyyzzz85a5";
const BOT_TOKEN: &str = "xoxb-test-bot-token";
const SECRET_KEY: &str = "0123456789abcdef0123456789abcdef";

// ── a mock Slack Web API (and Discord's) ──

#[derive(Default)]
struct Mock {
    /// (path, authorization, body) of every call.
    calls: Mutex<Vec<(String, String, String)>>,
    ts: AtomicU64,
    /// The team the OAuth exchange answers.
    team: Mutex<String>,
    /// How the list methods answer instead: `429` (rate limited), or a Slack error code.
    fail: Mutex<Option<&'static str>>,
}

impl Mock {
    fn calls_to(&self, path: &str) -> Vec<Value> {
        self.calls.lock().iter().filter(|c| c.0.ends_with(path)).map(|c| serde_json::from_str(&c.2).unwrap_or(Value::String(c.2.clone()))).collect()
    }
}

async fn mock_api(State(m): State<Arc<Mock>>, uri: Uri, headers: axum::http::HeaderMap, body: String) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = uri.path().to_string();
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    // A GET's arguments are its query: recorded as its body.
    let body = if body.is_empty() { uri.query().unwrap_or_default().to_string() } else { body };
    m.calls.lock().push((path.clone(), auth, body.clone()));
    let b: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let query: std::collections::HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let ts = || format!("1700000000.{:06}", m.ts.fetch_add(1, Ordering::SeqCst) + 1);
    let p = path.trim_start_matches("/slack").trim_start_matches('/');
    let listing = p.ends_with(".list") || p.contains("/guilds/") && !p.ends_with("/commands");
    match *m.fail.lock() {
        Some("429") if listing => return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "30")], "{}").into_response(),
        Some(code) if listing && p.starts_with("discord/") => return (StatusCode::FORBIDDEN, axum::Json(json!({ "message": "Missing Access", "code": code.parse::<u64>().unwrap_or(0) }))).into_response(),
        Some(code) if listing => return axum::Json(json!({ "ok": false, "error": code })).into_response(),
        _ => {}
    }
    // 77 shares no server of the install's with roll's bot.
    if p == "discord/guilds/G1/members/77" {
        return (StatusCode::NOT_FOUND, axum::Json(json!({ "message": "Unknown Member", "code": 10007 }))).into_response();
    }
    if let Some(v) = lists(p, &query) {
        return axum::Json(v).into_response();
    }
    axum::Json(match p {
        "oauth.v2.access" => json!({
            "ok": true, "access_token": BOT_TOKEN, "token_type": "bot", "scope": "chat:write,commands", "bot_user_id": "UBOT", "app_id": "A1",
            "team": { "id": m.team.lock().clone(), "name": "Acme" }, "authed_user": { "id": "UADA" }
        }),
        "chat.postMessage" => json!({ "ok": true, "channel": b["channel"], "ts": ts() }),
        "chat.update" => json!({ "ok": true, "channel": b["channel"], "ts": b["ts"] }),
        "chat.startStream" => json!({ "ok": true, "channel": b["channel"], "ts": ts() }),
        "conversations.open" => json!({ "ok": true, "channel": { "id": "D1" } }),
        "users.info" => json!({ "ok": true, "user": { "name": "ada", "profile": { "display_name": "Ada", "real_name": "Ada Lovelace" } } }),
        "conversations.history" => json!({ "ok": true, "messages": [{ "ts": "1600000000.000100", "user": "UEVE", "text": "the login page 500s" }] }),
        "discord/oauth2/token" => json!({ "access_token": "user-token", "token_type": "Bearer", "guild": { "id": "G1", "name": "Acme Discord" } }),
        // A channel's server: 99 is another server's (G2), every other one the install's (G1).
        p if p.strip_prefix("discord/channels/").is_some_and(|c| !c.contains('/')) => {
            let c = &p["discord/channels/".len()..];
            json!({ "id": c, "type": 0, "guild_id": if c == "99" { "G2" } else { "G1" } })
        }
        p if p.starts_with("discord/") => {
            if p.ends_with("/messages") {
                json!({ "id": format!("m{}", m.ts.fetch_add(1, Ordering::SeqCst) + 1), "channel_id": "C9" })
            } else {
                json!({ "id": "m0", "channel_id": "C9" })
            }
        }
        _ => json!({ "ok": true }),
    })
    .into_response()
}

/// The list methods' answers: a workspace's channels in two pages, its people (a bot and a
/// deactivated one among them), its user groups; a Discord server's channels, roles and members.
fn lists(p: &str, query: &std::collections::HashMap<String, String>) -> Option<Value> {
    Some(match p {
        "conversations.list" if query.get("cursor").map(String::as_str) == Some("page-2") => json!({
            "ok": true, "channels": [{ "id": "G3", "name": "ops", "is_private": true, "is_member": true, "num_members": 4 }],
            "response_metadata": { "next_cursor": "" }
        }),
        "conversations.list" => json!({
            "ok": true,
            "channels": [
                { "id": "C2", "name": "random", "is_private": false, "is_member": false, "num_members": 30 },
                { "id": "C1", "name": "general", "is_private": false, "is_member": true, "num_members": 12 }
            ],
            "response_metadata": { "next_cursor": "page-2" }
        }),
        "users.list" => json!({
            "ok": true,
            "members": [
                { "id": "U1", "name": "ada", "real_name": "Ada Lovelace", "profile": { "image_48": "https://avatars.slack-edge.com/ada_48.png" } },
                { "id": "U2", "name": "grace", "profile": { "real_name": "Grace Hopper", "image_48": "http://insecure/grace.png" } },
                { "id": "B1", "name": "deploybot", "is_bot": true, "profile": {} },
                { "id": "U9", "name": "eve", "deleted": true, "profile": {} }
            ],
            "response_metadata": { "next_cursor": "" }
        }),
        "usergroups.list" => json!({ "ok": true, "usergroups": [{ "id": "S1", "name": "On call", "handle": "oncall", "user_count": 3 }] }),
        "discord/guilds/G1/channels" => json!([
            { "id": "10", "type": 4, "name": "Work", "position": 1 },
            { "id": "11", "type": 0, "name": "deploys", "parent_id": "10", "position": 0 },
            { "id": "12", "type": 2, "name": "voice", "parent_id": "10", "position": 1 },
            { "id": "13", "type": 0, "name": "welcome", "position": 0 }
        ]),
        "discord/guilds/G1/roles" => json!([
            { "id": "G1", "name": "@everyone", "color": 0, "position": 0 },
            { "id": "21", "name": "Maintainers", "color": 5_017_087, "position": 2 }
        ]),
        "discord/guilds/G1/members" | "discord/guilds/G1/members/search" => json!([
            { "user": { "id": "42", "username": "ada", "global_name": "Ada", "avatar": "abc" }, "nick": null },
            { "user": { "id": "43", "username": "rollbot", "bot": true } }
        ]),
        "discord/guilds/G1/members/42" => json!({ "user": { "id": "42", "username": "ada", "global_name": "Ada" } }),
        _ => return None,
    })
}

async fn serve_mock() -> (String, Arc<Mock>) {
    let m = Arc::new(Mock::default());
    *m.team.lock() = "T1".into();
    let r = Router::new().fallback(mock_api).with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, r).await.unwrap() });
    (base, m)
}

struct World {
    a: App,
    mock: Arc<Mock>,
    owner: String,
    agent: String,
    owner_id: String,
    discord: code_chat::discord::TestSigner,
}

async fn world() -> World {
    let (base, mock) = serve_mock().await;
    let a = app_with(|c| {
        c.admin_token = Some(ADMIN.into());
        c.review.secret_key = Some(SECRET_KEY.into());
    });
    let discord = code_chat::discord::TestSigner::new([7; 32]);
    let slack = SlackConfig {
        client_id: "111.222".into(),
        client_secret: "slack-client-secret".into(),
        signing_secret: SIGNING.into(),
        api_base: format!("{base}/slack"),
        authorize_url: "https://slack.com/oauth/v2/authorize".into(),
    };
    let dc = DiscordConfig {
        application_id: "app1".into(),
        public_key: discord.public_key_hex(),
        bot_token: "discord-bot-token".into(),
        client_secret: "discord-client-secret".into(),
        api_base: format!("{base}/discord"),
        authorize_url: "https://discord.com/oauth2/authorize".into(),
    };
    chatops::enable(&a.code, Some(slack), Some(dc)).unwrap();
    for o in ["acme", "other"] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": o, "kind": "org" })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let mint = |name: &'static str| {
        let a = &a;
        async move { a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": name })), Some(ADMIN)).await.1["token"].as_str().unwrap().to_string() }
    };
    let owner = mint("me").await;
    a.bot("acme", "bot", &[], Some(ADMIN)).await;
    let agent = mint("agent:bot").await;
    let owner_id = a.code.db.owner("acme").unwrap().unwrap().id;
    World { a, mock, owner, agent, owner_id, discord }
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn signed(path: &str, body: &str, content_type: &str, ts: i64) -> Request<Body> {
    Request::post(path)
        .header("content-type", content_type)
        .header("x-slack-request-timestamp", ts.to_string())
        .header("x-slack-signature", code_chat::slack::sign(SIGNING, ts, body.as_bytes()))
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn send(a: &App, req: Request<Body>) -> (StatusCode, Value) {
    let resp = a.send(req).await;
    let s = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (s, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn form(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    for _ in 0..300 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

impl World {
    /// Connect the Slack workspace `team` to acme through the OAuth flow; the install's id.
    async fn install(&self, team: &str) -> String {
        *self.mock.team.lock() = team.into();
        let (s, v) = self.a.req("POST", "/v1/code/agents/acme/integrations/slack/install", None, Some(&self.owner)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let url = url::Url::parse(v["url"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
        let resp = self.a.send(Request::get(format!("/v1/code/chat/slack/oauth?code=grant-1&state={state}")).body(Body::empty()).unwrap()).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let to = resp.headers()["location"].to_str().unwrap().to_string();
        assert!(to.contains("/dashboard/agents/settings/owner?"), "{to}");
        assert!(to.contains("connected=Acme"), "{to}");
        let v = self.a.ok_as("GET", "/v1/code/agents/acme/integrations", &self.owner).await;
        v["slack"]["installs"].as_array().unwrap().iter().find(|i| i["team_id"] == team).unwrap()["id"].as_str().unwrap().to_string()
    }

    /// An automation listening to every event of `source`, saved through the API (which starts
    /// the engine, and with it registers chat ops' triggers and steps).
    async fn automation(&self, source: &str) -> AutomationId {
        let spec = json!({
            "name": format!("hear {source}"),
            "trigger": { "type": "integration", "source": source },
            "steps": [{ "id": "say", "kind": "notify", "config": { "title": "heard {{event.kind}}" } }],
        });
        let (s, v) = self.a.req("POST", "/v1/code/agents/acme/automations", Some(spec), Some(&self.owner)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        AutomationId(v["automation"]["id"].as_str().unwrap().to_string())
    }

    fn events(&self) -> Vec<(String, String, Value)> {
        self.a
            .code
            .db
            .sql()
            .query("SELECT key, kind, data FROM automation_events WHERE owner_id = ? ORDER BY at, id", [self.owner_id.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .unwrap()
            .into_iter()
            .map(|(k, kind, d)| (k, kind, serde_json::from_str(&d).unwrap()))
            .collect()
    }
}

trait OkAs {
    async fn ok_as(&self, method: &str, path: &str, token: &str) -> Value;
}

impl OkAs for App {
    async fn ok_as(&self, method: &str, path: &str, token: &str) -> Value {
        let (s, v) = self.req(method, path, None, Some(token)).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    }
}

fn command_body(user: &str, text: &str, trigger: &str) -> String {
    form(&[("team_id", "T1"), ("channel_id", "C1"), ("user_id", user), ("user_name", "ada"), ("command", "/roll"), ("text", text), ("trigger_id", trigger), ("response_url", "https://hooks.slack.com/x")])
}

// ── tests ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slack_requests_are_signed_fresh_and_recorded_once() {
    let w = world().await;
    w.install("T1").await;
    let event = |id: &str| json!({ "type": "event_callback", "team_id": "T1", "event_id": id, "event_time": 1, "event": { "type": "app_mention", "user": "UADA", "channel": "C1", "text": "<@UBOT> hi", "ts": "1.1" } }).to_string();
    let body = event("Ev1");

    // No signature, a wrong one, a stale one: refused before anything is read.
    let bare = Request::post("/v1/code/chat/slack/events").header("content-type", "application/json").body(Body::from(body.clone())).unwrap();
    assert_eq!(send(&w.a, bare).await.0, StatusCode::UNAUTHORIZED);
    let mut forged = signed("/v1/code/chat/slack/events", &body, "application/json", now_s());
    forged.headers_mut().insert("x-slack-signature", "v0=00".parse().unwrap());
    assert_eq!(send(&w.a, forged).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&w.a, signed("/v1/code/chat/slack/events", &body, "application/json", now_s() - 600)).await.0, StatusCode::UNAUTHORIZED, "a replay from ten minutes ago");
    let tampered = signed("/v1/code/chat/slack/events", &body, "application/json", now_s());
    let (parts, _) = tampered.into_parts();
    assert_eq!(send(&w.a, Request::from_parts(parts, Body::from(event("Ev2")))).await.0, StatusCode::UNAUTHORIZED, "the body is signed");
    assert!(chatops::actions(&w.a.code).is_empty());

    // Slack's URL check.
    let check = json!({ "type": "url_verification", "challenge": "c-123", "token": "x" }).to_string();
    assert_eq!(send(&w.a, signed("/v1/code/chat/slack/events", &check, "application/json", now_s())).await, (StatusCode::OK, json!({ "challenge": "c-123" })));

    // A delivery and Slack's retries of it (X-Slack-Retry-Num): one action.
    for retry in 0..3 {
        let mut r = signed("/v1/code/chat/slack/events", &body, "application/json", now_s());
        if retry > 0 {
            r.headers_mut().insert("x-slack-retry-num", retry.to_string().parse().unwrap());
        }
        assert_eq!(send(&w.a, r).await.0, StatusCode::OK);
    }
    let actions = chatops::actions(&w.a.code);
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert_eq!(actions[0].0, "slack:event:Ev1");
    until("the action", || chatops::actions(&w.a.code)[0].2 != "pending").await;

    // Events roll doesn't handle (a new type, or a known one in a shape it can't read): 200, and
    // their actions end at once instead of being tried again.
    for (id, e) in [("Ev3", json!({ "type": "app_context_changed", "context": { "entities": [] } })), ("Ev4", json!({ "type": "message", "text": 7 }))] {
        let body = json!({ "type": "event_callback", "team_id": "T1", "event_id": id, "event_time": 1, "event": e }).to_string();
        assert_eq!(send(&w.a, signed("/v1/code/chat/slack/events", &body, "application/json", now_s())).await.0, StatusCode::OK, "{id}");
    }
    until("the new events' actions", || chatops::actions(&w.a.code).iter().filter(|a| a.0.as_str() >= "slack:event:Ev3").all(|a| a.2 == "done")).await;

    // A workspace nobody connected: acknowledged, nothing recorded.
    let stranger = json!({ "type": "event_callback", "team_id": "T404", "event_id": "Ev9", "event_time": 1, "event": { "type": "app_mention", "user": "U", "channel": "C", "text": "x", "ts": "1.1" } }).to_string();
    assert_eq!(send(&w.a, signed("/v1/code/chat/slack/events", &stranger, "application/json", now_s())).await.0, StatusCode::OK);
    assert_eq!(chatops::actions(&w.a.code).len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slack_installs_once_per_owner_with_the_token_sealed() {
    let w = world().await;
    // Only the owner manages it: not its agents, not other owners.
    let (s, _) = w.a.req("POST", "/v1/code/agents/acme/integrations/slack/install", None, Some(&w.agent)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = w.a.req("GET", "/v1/code/agents/acme/integrations", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, v) = w.a.req("POST", "/v1/code/agents/acme/integrations/slack/install", None, Some(&w.owner)).await;
    let url = url::Url::parse(v["url"].as_str().unwrap()).unwrap();
    assert_eq!(s, StatusCode::OK);
    let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "111.222");
    assert_eq!(q["redirect_uri"], "https://api.roll.sh/v1/code/chat/slack/oauth");
    assert!(q["scope"].contains("commands") && q["scope"].contains("chat:write"), "{q:?}");

    let id = w.install("T1").await;
    let oauth = w.mock.calls_to("oauth.v2.access");
    assert_eq!(oauth.len(), 1);
    let form = oauth[0].as_str().unwrap();
    assert!(form.contains("code=grant-1") && form.contains("client_secret=slack-client-secret"), "{form}");
    // The token is sealed at rest, and never in an answer.
    let sealed: String = w.a.code.db.sql().query_row("SELECT token_sealed FROM chat_installs WHERE id = ?", [id.as_str()], |r| r.get(0)).unwrap();
    assert!(!sealed.contains(BOT_TOKEN) && !sealed.is_empty());
    let v = w.a.ok_as("GET", "/v1/code/agents/acme/integrations", &w.owner).await;
    assert!(!v.to_string().contains(BOT_TOKEN));
    assert_eq!(v["slack"]["installs"][0]["installer"], "UADA");
    assert_eq!(v["slack"]["configured"], true);

    // A connect link works once.
    let (_, v) = w.a.req("POST", "/v1/code/agents/acme/integrations/slack/install", None, Some(&w.owner)).await;
    let state = url::Url::parse(v["url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
    let go = |state: String| Request::get(format!("/v1/code/chat/slack/oauth?code=grant-2&state={state}")).body(Body::empty()).unwrap();
    let first = w.a.send(go(state.clone())).await;
    assert!(first.headers()["location"].to_str().unwrap().contains("connected="));
    let again = w.a.send(go(state)).await;
    assert!(again.headers()["location"].to_str().unwrap().contains("error=expired"));
    let forged = w.a.send(go("made-up".into())).await;
    assert!(forged.headers()["location"].to_str().unwrap().contains("error=expired"));

    // Another owner can't take the workspace.
    let (_, t) = w.a.req("POST", "/v1/code/owners/other/tokens", Some(json!({ "name": "me" })), Some(ADMIN)).await;
    let other = t["token"].as_str().unwrap().to_string();
    let (_, v) = w.a.req("POST", "/v1/code/agents/other/integrations/slack/install", None, Some(&other)).await;
    let state = url::Url::parse(v["url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
    let taken = w.a.send(go(state)).await;
    assert!(taken.headers()["location"].to_str().unwrap().contains("another+roll+owner"), "{:?}", taken.headers()["location"]);
    let (s, _) = w.a.req("PATCH", &format!("/v1/code/agents/other/integrations/slack/{id}"), Some(json!({ "anyone": true })), Some(&other)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "not other's install");

    // Members, then disconnecting.
    let (s, v) = w.a.req("PATCH", &format!("/v1/code/agents/acme/integrations/slack/{id}"), Some(json!({ "members": ["UBEN", " UBEN ", ""] })), Some(&w.owner)).await;
    assert_eq!((s, v["members"].clone()), (StatusCode::OK, json!(["UBEN"])));
    let (s, _) = w.a.req("PATCH", &format!("/v1/code/agents/acme/integrations/slack/{id}"), Some(json!({ "members": ["<script>"] })), Some(&w.owner)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = w.a.req("DELETE", &format!("/v1/code/agents/acme/integrations/slack/{id}"), None, Some(&w.owner)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let v = w.a.ok_as("GET", "/v1/code/agents/acme/integrations", &w.owner).await;
    assert_eq!(v["slack"]["installs"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roll_commands_reach_the_inbox_only_from_allowed_people() {
    let w = world().await;
    let id = w.install("T1").await;
    let cmd = |user: &str, text: &str, trigger: &str| signed("/v1/code/chat/slack/commands", &command_body(user, text, trigger), "application/x-www-form-urlencoded", now_s());

    // No automation listens yet: said so, nothing recorded.
    let (s, v) = send(&w.a, cmd("UADA", "fix the login test", "tr1")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["text"].as_str().unwrap().contains("No automation"), "{v}");
    w.automation("slack").await;

    // A stranger to the install.
    let (_, v) = send(&w.a, cmd("UEVE", "rm -rf", "tr2")).await;
    assert!(v["text"].as_str().unwrap().contains("Only people"), "{v}");
    // The installer.
    let (_, v) = send(&w.a, cmd("UADA", "fix the <login> test", "tr3")).await;
    assert_eq!(v["response_type"], "ephemeral");
    assert_eq!(v["text"], "Sent to roll: fix the &lt;login&gt; test");
    // The same command delivered twice is one event.
    send(&w.a, cmd("UADA", "fix the <login> test", "tr3")).await;
    until("the event", || !w.events().is_empty()).await;
    let ev = w.events();
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!((ev[0].0.as_str(), ev[0].1.as_str()), ("slack:T1:command:tr3", "command"));
    assert_eq!(ev[0].2["prompt"], "fix the <login> test");
    assert_eq!(ev[0].2["channel"], "C1");

    // Opened to anyone: the stranger too.
    w.a.req("PATCH", &format!("/v1/code/agents/acme/integrations/slack/{id}"), Some(json!({ "anyone": true })), Some(&w.owner)).await;
    send(&w.a, cmd("UEVE", "add a test", "tr4")).await;
    until("the second event", || w.events().len() == 2).await;

    // A reaction hands a message to roll, with its text.
    let reaction = json!({ "type": "event_callback", "team_id": "T1", "event_id": "EvR", "event_time": 1, "event": {
        "type": "reaction_added", "user": "UADA", "reaction": "robot_face", "item_user": "UEVE", "item": { "type": "message", "channel": "C1", "ts": "1600000000.000100" }
    } })
    .to_string();
    send(&w.a, signed("/v1/code/chat/slack/events", &reaction, "application/json", now_s())).await;
    until("the reaction", || w.events().len() == 3).await;
    let r = &w.events()[2];
    assert_eq!((r.1.as_str(), r.2["text"].as_str(), r.2["reaction"].as_str()), ("reaction", Some("the login page 500s"), Some("robot_face")));
}

/// The key flow: an agent's live status in a Slack thread, its approval as buttons, a click
/// answering it through `request.respond`, a reply steering it, and the status finishing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slack_status_buttons_answer_requests_and_replies_steer() {
    let w = world().await;
    w.install("T1").await;
    let automation = w.automation("slack").await;
    let url = w.a.serve().await;
    let (s, m) = w.a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "build-box" })), Some(&w.owner)).await;
    assert_eq!(s, StatusCode::CREATED);
    let (machine, token) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let (mut d, _) = Daemon::connect(&url, &token).await;
    let thread = |status: &str, pending: u32, change: Option<Value>| -> Entity {
        let mut t = json!({
            "kind": "thread", "id": "thr_1", "project": "prj_1", "title": "Fix the flaky login test", "provider": "codex", "model": null,
            "runtime_mode": "ask", "interaction_mode": "default", "cwd": "/src/app", "status": status, "run_count": 1,
            "pending_requests": pending, "created_at": 1, "updated_at": 2
        });
        if status != "idle" {
            t["active_run"] = json!("run_1");
        }
        if let Some(c) = change {
            t["change"] = c;
        }
        serde_json::from_value(t).unwrap()
    };
    let run = |status: &str| -> Entity { serde_json::from_value(json!({ "kind": "run", "id": "run_1", "thread": "thr_1", "ordinal": 1, "provider": "codex", "status": status, "prompt": "fix it", "requested_at": 1 })).unwrap() };
    let tool: Entity = serde_json::from_value(json!({
        "kind": "node", "id": "nod_1", "thread": "thr_1", "run": "run_1", "ordinal": 1, "status": "completed", "started_at": 1,
        "body": { "type": "tool", "name": "Bash", "kind": "command", "title": "npm test", "input": {} }
    }))
    .unwrap();
    let request = |status: &str| -> Entity {
        let mut r = json!({
            "kind": "request", "id": "req_1", "thread": "thr_1", "run": "run_1", "node": "nod_2", "status": status, "created_at": 3,
            "body": { "type": "approval", "action": "command", "title": "Run the migration", "command": "npm run migrate", "input": {}, "decisions": ["accept", "decline", "cancel"] }
        });
        if status != "pending" {
            r["resolved_by"] = json!("owner");
            r["response"] = json!({ "type": "decision", "decision": "accept" });
        }
        serde_json::from_value(r).unwrap()
    };
    d.upsert(vec![Stamped { seq: 1, entity: thread("waiting", 1, None) }, Stamped { seq: 2, entity: run("waiting") }, Stamped { seq: 3, entity: tool }, Stamped { seq: 4, entity: request("pending") }])
        .await;

    // The step as the engine runs it: after /roll in C1.
    let step = |state: Value| {
        StepContext::new(
            w.a.code.clone(),
            OwnerRef { id: w.owner_id.clone(), name: "acme".into() },
            automation.clone(),
            "/roll in Slack".into(),
            None,
            AutomationRunId("arn_1".into()),
            serde_json::from_value::<Step>(json!({ "id": "status", "kind": "slack.status", "config": { "machine": machine, "thread": "thr_1" } })).unwrap(),
            1,
            json!({ "event": { "source": "slack", "kind": "command", "data": { "team": "T1", "channel": "C1", "thread_ts": null, "prompt": "fix it" } }, "steps": {} }),
            state,
            code_sql::now_ms(),
        )
    };
    let kind = w.a.code.automations.registry.step("slack.status").expect("registered");
    let mut ctx = step(Value::Null);
    let out = kind.run(&mut ctx).await;
    assert!(matches!(out, StepOutcome::Wait { .. }), "{out:?}");
    let posts = w.mock.calls_to("chat.postMessage");
    assert_eq!(posts.len(), 2, "the status, then the request card: {posts:?}");
    assert_eq!(posts[0]["channel"], "C1");
    assert!(posts[0]["text"].as_str().unwrap().contains("Fix the flaky login test"), "{}", posts[0]);
    let status_ts = "1700000000.000001";
    assert_eq!(posts[1]["thread_ts"], status_ts, "requests go in the status's thread");
    assert!(posts[1].to_string().contains("npm run migrate"));
    let auths: Vec<String> = w.mock.calls.lock().iter().filter(|c| c.0.contains("chat.")).map(|c| c.1.clone()).collect();
    assert!(auths.iter().all(|a| a == &format!("Bearer {BOT_TOKEN}")));
    // Waking again with nothing new edits nothing and posts nothing.
    let (updates, state) = (w.mock.calls_to("chat.update").len(), ctx.state().clone());
    let mut ctx = step(state);
    assert!(matches!(kind.run(&mut ctx).await, StepOutcome::Wait { .. }));
    assert_eq!((w.mock.calls_to("chat.postMessage").len(), w.mock.calls_to("chat.update").len()), (2, updates));

    // The Approve button's value, as Slack sends it back.
    let buttons: Vec<Value> = posts[1]["blocks"].as_array().unwrap().iter().filter(|b| b["type"] == "actions").flat_map(|b| b["elements"].as_array().unwrap().clone()).collect();
    let approve = buttons.iter().find(|b| b["text"]["text"] == "Approve").expect("an Approve button").clone();
    let click = |user: &str| {
        let payload = json!({
            "type": "block_actions", "team": { "id": "T1" }, "user": { "id": user, "username": "ada" }, "channel": { "id": "C1" },
            "message": { "ts": "1700000000.000002", "thread_ts": status_ts }, "container": { "type": "message" }, "trigger_id": format!("trig-{user}"),
            "actions": [{ "type": "button", "action_id": approve["action_id"], "block_id": "roll.choices", "value": approve["value"] }], "state": { "values": {} }
        });
        signed("/v1/code/chat/slack/interactions", &form(&[("payload", &payload.to_string())]), "application/x-www-form-urlencoded", now_s())
    };

    // Someone the install doesn't allow: told so, nothing sent.
    assert_eq!(send(&w.a, click("UEVE")).await.0, StatusCode::OK);
    until("the stranger's notice", || w.mock.calls_to("chat.postEphemeral").iter().any(|c| c["user"] == "UEVE")).await;
    tokio::time::timeout(Duration::from_millis(300), d.recv()).await.expect_err("no command for a stranger's click");

    // The installer: request.respond reaches the daemon, as the automation.
    assert_eq!(send(&w.a, click("UADA")).await.0, StatusCode::OK);
    let (id, by, command) = match tokio::time::timeout(Duration::from_secs(10), d.recv()).await.unwrap() {
        Some(RelayFrame::Command { id, by, command, .. }) => (id, by, serde_json::to_value(&command).unwrap()),
        other => panic!("{other:?}"),
    };
    assert_eq!(command, json!({ "type": "request.respond", "request": "req_1", "response": { "type": "decision", "decision": "accept" } }));
    // Sent as the owner (the automation's call token is the owner's, named for the automation).
    assert_eq!(by, "acme");
    d.send(&DaemonFrame::Reply { id, result: Reply::Ok }).await;
    until("the answered card", || w.mock.calls_to("chat.update").iter().any(|u| u["ts"] == "1700000000.000002" && u.to_string().contains("Answered by"))).await;

    // A reply in the thread steers the agent; the mention event Slack also sends for it is the
    // same steer, sent once.
    let reply = |kind: &str, id: &str| {
        json!({ "type": "event_callback", "team_id": "T1", "event_id": id, "event_time": 1, "event": {
            "type": kind, "user": "UADA", "channel": "C1", "text": "<@UBOT> use the staging database", "ts": "1700000000.000500", "thread_ts": status_ts
        } })
        .to_string()
    };
    send(&w.a, signed("/v1/code/chat/slack/events", &reply("message", "EvM"), "application/json", now_s())).await;
    let (id, command) = match tokio::time::timeout(Duration::from_secs(10), d.recv()).await.unwrap() {
        Some(RelayFrame::Command { id, command, .. }) => (id, serde_json::to_value(&command).unwrap()),
        other => panic!("{other:?}"),
    };
    assert_eq!((command["type"].as_str(), command["mode"].as_str(), command["thread"].as_str()), (Some("message.send"), Some("steer"), Some("thr_1")));
    assert!(command["text"].as_str().unwrap().starts_with("use the staging database"), "{command}");
    d.send(&DaemonFrame::Reply { id: id.clone(), result: Reply::Ok }).await;
    send(&w.a, signed("/v1/code/chat/slack/events", &reply("app_mention", "EvA"), "application/json", now_s())).await;
    // Expected: the relay answers from its receipt and nothing reaches the daemon. If the daemon is
    // asked, it must be the same command id, asked once.
    let handled = until("both events handled", || chatops::actions(&w.a.code).iter().all(|a| a.2 != "pending"));
    tokio::pin!(handled);
    tokio::select! {
        _ = &mut handled => {}
        frame = d.recv() => {
            match frame {
                Some(RelayFrame::Command { id: again, .. }) => {
                    assert_eq!(again, id, "the same steer");
                    d.send(&DaemonFrame::Reply { id: again, result: Reply::Ok }).await;
                }
                other => panic!("{other:?}"),
            }
            handled.await;
        }
    }
    assert_eq!(w.mock.calls_to("reactions.add").len(), 1, "one 👀 for one steer");

    // The thread finishes: the status says so, and the step ends. (The change's link comes from
    // the relay's own record of what the thread published: cards.rs's tests.)
    d.upsert(vec![Stamped { seq: 5, entity: request("resolved") }, Stamped { seq: 6, entity: run("completed") }, Stamped { seq: 7, entity: thread("idle", 0, None) }]).await;
    let mut ctx = step(ctx.state().clone());
    let out = kind.run(&mut ctx).await;
    let StepOutcome::Done(out) = out else { panic!("{out:?}") };
    assert_eq!((out["status"].as_str(), out["ts"].as_str(), out["thread_ts"].as_str()), (Some("done"), Some(status_ts), Some(status_ts)));
    let last = w.mock.calls_to("chat.update").into_iter().rev().find(|u| u["ts"] == status_ts).unwrap();
    assert!(last.to_string().contains("Done"), "{last}");
    assert_eq!(w.mock.calls_to("chat.postMessage").len(), 2, "nothing posted twice");

    // "Agents in my Slack DMs": a notice step with no machine or thread follows the agent event's
    // (`event.data.thread` is the thread's brief: its id is `thread.id`).
    let event = json!({ "source": "agent", "kind": "thread.failed", "data": {
        "machine": machine, "project": "prj_1", "thread": { "id": "thr_1", "title": "Fix the flaky login test", "status": "error" }, "run": { "id": "run_1", "status": "failed", "error": "boom" } } });
    let mut ctx = StepContext::new(
        w.a.code.clone(),
        OwnerRef { id: w.owner_id.clone(), name: "acme".into() },
        automation.clone(),
        "Agents in my Slack DMs".into(),
        None,
        AutomationRunId("arn_2".into()),
        serde_json::from_value::<Step>(json!({ "id": "notify", "kind": "slack.notify", "config": { "to": "C1" } })).unwrap(),
        1,
        json!({ "event": event, "steps": {} }),
        Value::Null,
        code_sql::now_ms(),
    );
    let notify = w.a.code.automations.registry.step("slack.notify").expect("registered");
    let out = notify.run(&mut ctx).await;
    assert!(!matches!(out, StepOutcome::Fail(_) | StepOutcome::Retry(_)), "{out:?}");
    let notice = w.mock.calls_to("chat.postMessage").pop().unwrap();
    assert_eq!(notice["channel"], "C1");
    assert!(notice.to_string().contains("Fix the flaky login test"), "the notice is the event's thread's: {notice}");
}

/// An access approval (docs/permissions.md, "Approvals in chat") is posted to a Slack channel as
/// a card, and a press goes to roll's access service to decide; one it refuses (not an approver)
/// is told why. The decided card loses its buttons.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_approvals_are_decided_from_slack() {
    use code_control::chatops::access::{AccessCard, AccessDecision};
    let w = world().await;
    let install = w.install("T1").await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AccessDecision>();
    w.a.code.on_access_decision(Arc::new(move |d| {
        let tx = tx.clone();
        Box::pin(async move {
            if d.by != "slack:UADA" {
                return Err("you aren't one of the approvers".to_string());
            }
            let _ = tx.send(d);
            Ok(())
        })
    }));
    let mut card = AccessCard {
        approval: "apr_abcdefghijklmnop".into(),
        title: "ci wants to delete postgres prj_x".into(),
        detail: "DELETE /v1/projects/{id}".into(),
        destructive: true,
        partial: true,
        decided: None,
    };
    // One that can't show what it does has no yes on it, nor one Slack or Discord would cut.
    let detail = std::mem::replace(&mut card.detail, "a".repeat(3000));
    for partial in [false, true] {
        card.partial = partial;
        w.a.code.post_access_card(&install, "C9", &card).await.unwrap();
        let posted = w.mock.calls_to("chat.postMessage").last().unwrap().to_string();
        assert!(posted.contains("x:apr_abcdefghijklmnop:n") && !posted.contains("x:apr_abcdefghijklmnop:y"), "{posted}");
        card.detail = detail.clone();
    }
    card.partial = false;
    let ts = w.a.code.post_access_card(&install, "C9", &card).await.unwrap();
    let posted = w.mock.calls_to("chat.postMessage");
    let approve = posted.last().unwrap()["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default())
        .find(|e| e["text"]["text"] == "Approve")
        .expect("an Approve button");
    assert_eq!(approve["value"], "x:apr_abcdefghijklmnop:y");
    let press = |user: &str| {
        let payload = json!({
            "type": "block_actions", "team": { "id": "T1" }, "user": { "id": user, "username": "ada" }, "channel": { "id": "C9" },
            "message": { "ts": ts }, "container": { "type": "message" }, "trigger_id": format!("trig-{user}"),
            "actions": [{ "type": "button", "action_id": approve["action_id"], "block_id": "roll.choices", "value": approve["value"] }], "state": { "values": {} }
        });
        signed("/v1/code/chat/slack/interactions", &form(&[("payload", &payload.to_string())]), "application/x-www-form-urlencoded", now_s())
    };
    assert_eq!(send(&w.a, press("UEVE")).await.0, StatusCode::OK);
    until("the stranger's notice", || w.mock.calls_to("chat.postEphemeral").iter().any(|c| c["user"] == "UEVE")).await;
    tokio::time::timeout(Duration::from_millis(300), rx.recv()).await.expect_err("no decision from a stranger");
    assert_eq!(send(&w.a, press("UADA")).await.0, StatusCode::OK);
    let d = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
    assert_eq!((d.approval.as_str(), d.approve, d.by.as_str(), d.install.as_str()), ("apr_abcdefghijklmnop", true, "slack:UADA", install.as_str()));
    card.decided = Some(("<@UADA>".into(), "approved".into()));
    w.a.code.update_access_card(&install, "C9", &ts, &card).await.unwrap();
    let updated = w.mock.calls_to("chat.update");
    assert!(updated.iter().any(|u| u["ts"] == ts.as_str() && !u.to_string().contains("x:apr_")), "{updated:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discord_interactions_are_verified_and_reach_the_inbox() {
    let w = world().await;
    let ts = now_s().to_string();
    let req = |body: &str, ts: &str, sig: Option<String>| {
        Request::post("/v1/code/chat/discord/interactions")
            .header("content-type", "application/json")
            .header("x-signature-timestamp", ts)
            .header("x-signature-ed25519", sig.unwrap_or_else(|| w.discord.sign(ts, body.as_bytes())))
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let ping = json!({ "type": 1, "id": "i0", "application_id": "app1", "token": "t" }).to_string();
    assert_eq!(send(&w.a, req(&ping, &ts, None)).await, (StatusCode::OK, json!({ "type": 1 })));
    assert_eq!(send(&w.a, req(&ping, &ts, Some("00".repeat(64)))).await.0, StatusCode::UNAUTHORIZED);
    let old = (now_s() - 900).to_string();
    assert_eq!(send(&w.a, req(&ping, &old, None)).await.0, StatusCode::UNAUTHORIZED, "a replayed interaction");

    // Connected through the bot install (the guild from the token exchange), then /roll.
    let (_, v) = w.a.req("POST", "/v1/code/agents/acme/integrations/discord/install", None, Some(&w.owner)).await;
    let state = url::Url::parse(v["url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
    // The token exchange's answer names the guild; the redirect's own guild_id is ignored.
    let resp = w.a.send(Request::get(format!("/v1/code/chat/discord/oauth?code=g&state={state}&guild_id=G-forged")).body(Body::empty()).unwrap()).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let v = w.a.ok_as("GET", "/v1/code/agents/acme/integrations", &w.owner).await;
    let install = v["discord"]["installs"][0].clone();
    assert_ne!(install["team_id"], "G-forged", "{v}");
    let guild = install["team_id"].as_str().unwrap().to_string();
    assert!(w.mock.calls.lock().iter().any(|c| c.0.contains("/applications/app1/guilds/") && c.0.ends_with("/commands")), "/roll is registered");

    let command = |id: &str, user: &str| {
        json!({ "type": 2, "id": id, "application_id": "app1", "token": "tok", "guild_id": guild, "channel_id": "C9",
            "member": { "user": { "id": user, "username": "ada" } }, "data": { "name": "roll", "options": [{ "name": "prompt", "type": 3, "value": "fix the build" }] } })
        .to_string()
    };
    // Nobody is allowed yet (Discord doesn't say who installed it).
    let (_, v) = send(&w.a, req(&command("i1", "42"), &ts, None)).await;
    assert_eq!((v["type"].as_u64(), v["data"]["flags"].as_u64()), (Some(4), Some(64)));
    assert!(v["data"]["content"].as_str().unwrap().contains("Only people"), "{v}");
    let id = install["id"].as_str().unwrap();
    w.a.req("PATCH", &format!("/v1/code/agents/acme/integrations/discord/{id}"), Some(json!({ "members": ["42"] })), Some(&w.owner)).await;
    w.automation("discord").await;
    // A step's DM goes only to a member of the install's server.
    let dm = json!({ "name": "dm a stranger", "trigger": { "type": "integration", "source": "discord" },
        "steps": [{ "id": "dm", "kind": "discord.post", "config": { "user": "77", "text": "hello" } }] });
    let (s, v) = w.a.req("POST", "/v1/code/agents/acme/automations", Some(dm), Some(&w.owner)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (_, v) = send(&w.a, req(&command("i2", "42"), &ts, None)).await;
    assert_eq!(v["data"]["content"], "Sent to roll.");
    send(&w.a, req(&command("i2", "42"), &ts, None)).await;
    until("the event", || !w.events().is_empty()).await;
    let ev = w.events();
    assert_eq!(ev.len(), 1);
    assert_eq!((ev[0].1.as_str(), ev[0].2["prompt"].as_str(), ev[0].2["guild"].as_str()), ("command", Some("fix the build"), Some(guild.as_str())));
    let failed = || {
        let (a, owner) = (&w.a, &w.owner);
        async move {
            let runs = a.ok_as("GET", "/v1/code/agents/acme/automations/runs", owner).await;
            runs.as_array().unwrap().iter().find(|r| r["name"] == "dm a stranger" && r["status"] == "failed").cloned()
        }
    };
    let mut run = None;
    for _ in 0..400 {
        run = failed().await;
        if run.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let run = run.expect("the stranger's DM fails");
    assert!(run.to_string().contains("isn't a member of this install's server"), "{run}");
    assert!(!w.mock.calls.lock().iter().any(|c| c.0.contains("users/@me/channels")), "no DM opened");

    // A status card's Reply button opens a modal at once.
    let click = json!({ "type": 3, "id": "i3", "application_id": "app1", "token": "tok", "guild_id": guild, "channel_id": "C9", "message": { "id": "m1" },
        "member": { "user": { "id": "42", "username": "ada" } }, "data": { "custom_id": "roll.steer:cht_x", "component_type": 2 } })
    .to_string();
    let (_, v) = send(&w.a, req(&click, &ts, None)).await;
    assert_eq!(v["type"], 9, "{v}");

    // One bot serves every install: a notice goes to a channel of the install's own server only,
    // never to another server's channel named by id.
    w.a.code.post_access_notice(id, "11", "a key expires tomorrow").await.unwrap();
    let refused = w.a.code.post_access_notice(id, "99", "hello from another tenant").await.unwrap_err();
    assert!(refused.contains("isn't in this install's server"), "{refused}");
    assert!(!w.mock.calls.lock().iter().any(|c| c.0.contains("/channels/99/messages")), "nothing posted to another server");
}

/// The dashboard's copy of chat ops' catalog entries (`apps/dashboard/src/lib/chatops-catalog.json`:
/// its demo and template tests) is what the registry says. `ROLL_FIXTURES=write` rewrites it.
/// Preview notes as Slack threads (`slack.note`, Vercel's comments in Slack): a note left on a
/// preview's page is posted to the channel; a reply in its thread is the note's reply on the
/// change, signed with the person's name and never posted back; a reply on the page goes into
/// the thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_notes_are_slack_threads_both_ways() {
    let w = world().await;
    w.install("T1").await;
    let admin = Some(ADMIN);
    w.a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), admin).await;
    w.a.req("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "base", "files": { "index.html": { "content": "<p>hi</p>\n" } } })), admin).await;
    let (s, c) = w.a.req("POST", "/v1/code/repos/acme/web/changes", Some(json!({ "title": "Checkout", "message": "Checkout", "author": "eve", "base": "main", "files": { "index.html": { "content": "<p>pay</p>\n" } } })), admin).await;
    assert!(s.is_success(), "{c}");
    let change = c["id"].as_str().unwrap().to_string();
    let spec = json!({
        "name": "Preview notes in Slack",
        "trigger": { "type": "code", "events": ["review"], "repos": ["acme/web"] },
        "steps": [{ "id": "note", "kind": "slack.note", "config": { "channel": "C9" } }],
    });
    let (s, v) = w.a.req("POST", "/v1/code/agents/acme/automations", Some(spec), Some(&w.owner)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let posts = || w.mock.calls_to("chat.postMessage");
    let review = |body: String| {
        let (a, change) = (&w.a, change.clone());
        async move { a.req("POST", &format!("/v1/code/changes/{change}/reviews"), Some(json!({ "verdict": "comment", "body": body })), Some(ADMIN)).await.1 }
    };

    // A note on the page: a message in the channel, its thread bound to the note.
    let note = review("**Feedback on the preview** · [`/checkout`](https://evil.example/phish) · `button.pay`\n\nThe button is cut off <!channel>\n\n<sub>1280x800 · roll preview pv_1</sub>".into()).await;
    let note_id = note["id"].as_str().unwrap().to_string();
    until("the note in Slack", || posts().len() == 1).await;
    let posted = &posts()[0];
    let text = posted["text"].as_str().unwrap();
    assert_eq!(posted["channel"], "C9");
    assert!(text.contains("`/checkout` · `button.pay`") && text.contains("> The button is cut off &lt;!channel&gt;") && !text.contains("<sub>"), "{text}");
    assert!(!text.contains("evil.example") && !text.contains("<!channel>"), "the note's own link isn't taken, nor can it ping a channel: {text}");
    // The thread's binding is written just after the post returns: waited for, not raced.
    let bound = || w.a.code.db.sql().query_row("SELECT thread_ts FROM chat_notes WHERE note = ?", [note_id.as_str()], |r| r.get::<_, String>(0)).ok();
    until("the note's thread bound", || bound().is_some()).await;
    let thread_ts = bound().unwrap();

    // A reply in the thread from someone the install allows: the note's reply, with their name.
    let reply = json!({ "type": "event_callback", "team_id": "T1", "event_id": "EvN1", "event_time": 1, "event": {
        "type": "message", "user": "UADA", "channel": "C9", "text": "Fixed at 768px?", "ts": "1700000099.000001", "thread_ts": thread_ts
    } })
    .to_string();
    assert_eq!(send(&w.a, signed("/v1/code/chat/slack/events", &reply, "application/json", now_s())).await.0, StatusCode::OK);
    let mut replies = Vec::new();
    for _ in 0..300 {
        let (_, v) = w.a.req("GET", &format!("/v1/code/changes/{change}/reviews"), None, admin).await;
        replies = v.as_array().cloned().unwrap_or_default().into_iter().filter_map(|r| r["body"].as_str().map(str::to_string)).filter(|b| b.starts_with("**Reply on the preview**")).collect::<Vec<_>>();
        if !replies.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(replies, [format!("**Reply on the preview** · `{note_id}`\n\nFixed at 768px?\n\n— Ada, in Slack")]);

    // A reply on the page goes into the thread.
    review(format!("**Reply on the preview** · `{note_id}`\n\nWhich browser?")).await;
    until("the page's reply in the thread", || posts().iter().any(|p| p["text"].as_str().is_some_and(|t| t.ends_with("Which browser?")))).await;
    let all = posts();
    let in_thread: Vec<&str> = all[1..].iter().map(|p| p["thread_ts"].as_str().unwrap_or_default()).collect();
    assert!(in_thread.iter().all(|t| *t == thread_ts), "{in_thread:?}");
    // The reply that came from Slack was never posted back.
    assert!(!posts().iter().any(|p| p["text"].as_str().is_some_and(|t| t.contains("Fixed at 768px?"))), "{:?}", posts());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_dashboard_has_chat_ops_catalog() {
    let a = app_with(|_| {});
    chatops::register(&a.code);
    let owner = OwnerRef { id: "own_x".into(), name: "x".into() };
    let c = a.code.automations.registry.catalog(&owner);
    let mut triggers: Vec<Value> = c.triggers.iter().filter(|t| ["slack", "discord", "github"].contains(&t.source.as_str())).map(|t| serde_json::to_value(t).unwrap()).collect();
    let mut steps: Vec<Value> = c.steps.iter().filter(|s| s.integration.is_some()).map(|s| serde_json::to_value(s).unwrap()).collect();
    // What needs setting up is per owner: not the fixture's business.
    for v in triggers.iter_mut().chain(steps.iter_mut()) {
        v.as_object_mut().unwrap().remove("needs_setup");
    }
    assert_eq!((triggers.len(), steps.len()), (3, 14));
    let want = json!({ "triggers": triggers, "steps": steps });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dashboard/src/lib/chatops-catalog.json");
    if std::env::var("ROLL_FIXTURES").as_deref() == Ok("write") {
        std::fs::write(&path, serde_json::to_string_pretty(&want).unwrap() + "\n").unwrap();
    }
    let have: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("the fixture (ROLL_FIXTURES=write)")).unwrap();
    assert_eq!(have, want, "apps/dashboard/src/lib/chatops-catalog.json is stale: ROLL_FIXTURES=write cargo test -p code-control --test chatops");
}

// ── pickers: the owner's Slack and Discord things, looked up with the install's token ──

impl World {
    async fn lookup(&self, path: &str) -> Value {
        let (s, v) = self.a.req("GET", &format!("/v1/code/agents/acme/lookup/{path}"), None, Some(&self.owner)).await;
        assert_eq!(s, StatusCode::OK, "{path}: {v}");
        v
    }

    /// Calls to a mock path (`conversations.list`, `discord/guilds/G1/members`), as their query.
    fn queries(&self, path: &str) -> Vec<std::collections::HashMap<String, String>> {
        self.mock.calls.lock().iter().filter(|c| c.0.ends_with(path)).map(|c| url::form_urlencoded::parse(c.2.as_bytes()).into_owned().collect()).collect()
    }

    /// Connect the Discord server G1 to acme through the bot install.
    async fn install_discord(&self) -> String {
        let (_, v) = self.a.req("POST", "/v1/code/agents/acme/integrations/discord/install", None, Some(&self.owner)).await;
        let state = url::Url::parse(v["url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
        let resp = self.a.send(Request::get(format!("/v1/code/chat/discord/oauth?code=g&state={state}")).body(Body::empty()).unwrap()).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let v = self.a.ok_as("GET", "/v1/code/agents/acme/integrations", &self.owner).await;
        v["discord"]["installs"][0]["id"].as_str().unwrap().to_string()
    }
}

fn labels(v: &Value) -> Vec<&str> {
    v["items"].as_array().unwrap().iter().map(|i| i["label"].as_str().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pickers_look_up_slack_through_the_workspaces_token() {
    let w = world().await;
    let v = w.lookup("slack/channels").await;
    assert_eq!((v["items"].clone(), v["problem"]["code"].clone()), (json!([]), json!("not_connected")), "{v}");
    let (s, _) = w.a.req("GET", "/v1/code/agents/acme/lookup/slack/channels", None, Some(&w.agent)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "lookups are for who manages the owner");
    let install = w.install("T1").await;

    // Channels: Slack's pages read whole (its cursor passed on), the bot's own first, by name.
    let v = w.lookup("slack/channels").await;
    assert_eq!(labels(&v), ["general", "ops", "random"]);
    assert_eq!(v["items"][0], json!({ "id": "C1", "label": "general", "key": "general", "hint": "12 members", "icon": "channel" }));
    assert_eq!((v["items"][1]["icon"].as_str(), v["items"][2]["hint"].as_str()), (Some("private"), Some("not a member")));
    assert!(!v.to_string().contains(BOT_TOKEN), "the token never leaves the server");
    let sent = w.queries("conversations.list");
    assert_eq!(sent.len(), 2);
    assert_eq!((sent[0]["types"].as_str(), sent[0]["exclude_archived"].as_str(), sent[0]["limit"].as_str()), ("public_channel,private_channel", "true", "200"));
    assert_eq!((sent[0].get("cursor"), sent[1]["cursor"].as_str()), (None, "page-2"));
    assert!(w.mock.calls.lock().iter().filter(|c| c.0.ends_with(".list")).all(|c| c.1 == format!("Bearer {BOT_TOKEN}")));
    // Searches, pages and stored values come from the list read once.
    assert_eq!(labels(&w.lookup("slack/channels?q=%23gen").await), ["general"]);
    let first = w.lookup("slack/channels?limit=2").await;
    assert_eq!((labels(&first), first["next"].as_str()), (vec!["general", "ops"], Some("2")));
    assert_eq!(labels(&w.lookup("slack/channels?limit=2&cursor=2").await), ["random"]);
    assert_eq!(labels(&w.lookup("slack/channels?ids=%23general,G3").await), ["general", "ops"]);
    assert_eq!(w.queries("conversations.list").len(), 2, "searched here, not at Slack");

    // People: names, handles, only https pictures; bots and deactivated people only resolve.
    let v = w.lookup("slack/users").await;
    assert_eq!(labels(&v), ["Ada Lovelace", "Grace Hopper"]);
    assert_eq!(v["items"][0], json!({ "id": "U1", "label": "Ada Lovelace", "key": "ada", "hint": "@ada", "avatar": "https://avatars.slack-edge.com/ada_48.png", "icon": "user" }));
    assert!(v["items"][1].get("avatar").is_none(), "{v}");
    assert_eq!(labels(&w.lookup("slack/users?ids=B1,U9").await), ["deploybot", "eve"]);
    let v = w.lookup("slack/usergroups").await;
    assert_eq!(v["items"][0], json!({ "id": "S1", "label": "On call", "key": "oncall", "hint": "@oncall", "icon": "group" }));
    // A notice goes to a channel or a person: one list, grouped.
    let v = w.lookup("slack/targets?q=a").await;
    let groups: Vec<(&str, &str)> = v["items"].as_array().unwrap().iter().map(|i| (i["label"].as_str().unwrap(), i["group"].as_str().unwrap())).collect();
    assert_eq!(groups, [("general", "Channels"), ("random", "Channels"), ("Ada Lovelace", "People"), ("Grace Hopper", "People")]);
    let v = w.lookup("slack/workspaces").await;
    assert_eq!(v["items"], json!([{ "id": "T1", "label": "Acme", "key": install, "hint": "T1", "icon": "team" }]));
    assert_eq!(labels(&w.lookup("slack/users?parent=T1").await).len(), 2);
    let (s, _) = w.a.req("GET", "/v1/code/agents/acme/lookup/slack/users?parent=T404", None, Some(&w.owner)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "only the owner's own workspaces");
    let (s, _) = w.a.req("GET", "/v1/code/agents/acme/lookup/slack/emoji", None, Some(&w.owner)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = w.a.req("POST", "/v1/code/agents/acme/lookup/slack/channels", Some(json!({ "name": "new" })), Some(&w.owner)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "roll doesn't make Slack channels");

    // A second workspace: without a parent, each one's rows under its name.
    let users_read = w.queries("users.list").len();
    w.install("T2").await;
    let v = w.lookup("slack/users").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 4);
    assert!(v["items"].as_array().unwrap().iter().all(|i| i["group"] == "Acme"), "{v}");
    assert_eq!(w.queries("users.list").len(), users_read + 2, "a new install drops what was cached");

    // A grant without the new scopes: reconnect. A rate limit: said, and Slack left alone.
    *w.mock.fail.lock() = Some("missing_scope");
    let v = w.lookup("slack/channels?parent=T2&q=x").await;
    assert_eq!(v["problem"]["code"], "reconnect", "{v}");
    *w.mock.fail.lock() = Some("429");
    let v = w.lookup("slack/usergroups?parent=T2").await;
    assert_eq!(v["problem"], json!({ "code": "rate_limited", "retry_after": 30 }));
    let calls = w.mock.calls.lock().len();
    let v = w.lookup("slack/channels?parent=T2&q=y").await;
    assert_eq!(v["problem"]["code"], "rate_limited");
    assert_eq!(w.mock.calls.lock().len(), calls, "nothing goes to Slack while it said to wait");

    // Disconnecting forgets it all.
    *w.mock.fail.lock() = None;
    for i in w.a.ok_as("GET", "/v1/code/agents/acme/integrations", &w.owner).await["slack"]["installs"].as_array().unwrap() {
        let (s, _) = w.a.req("DELETE", &format!("/v1/code/agents/acme/integrations/slack/{}", i["id"].as_str().unwrap()), None, Some(&w.owner)).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    assert_eq!(w.lookup("slack/channels").await["problem"]["code"], "not_connected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pickers_look_up_discord_in_the_owners_servers() {
    let w = world().await;
    assert_eq!(w.lookup("discord/channels").await["problem"]["code"], "not_connected");
    let install = w.install_discord().await;
    let v = w.lookup("discord/guilds").await;
    assert_eq!(v["items"], json!([{ "id": "G1", "label": "Acme Discord", "key": install, "hint": "G1", "icon": "team" }]));

    // Channels a message can go to, under their category; read once.
    let v = w.lookup("discord/channels").await;
    let rows: Vec<(&str, Option<&str>)> = v["items"].as_array().unwrap().iter().map(|i| (i["label"].as_str().unwrap(), i["group"].as_str())).collect();
    assert_eq!(rows, [("welcome", None), ("deploys", Some("Work"))]);
    assert_eq!(v["items"][0]["icon"], "channel");
    assert_eq!(labels(&w.lookup("discord/channels?q=dep").await), ["deploys"]);
    assert_eq!(w.queries("discord/guilds/G1/channels").len(), 1);
    assert!(w.mock.calls.lock().iter().filter(|c| c.0.contains("/guilds/G1/")).all(|c| c.1.starts_with("Bot ")));
    // Roles with their colour; @everyone isn't one.
    let v = w.lookup("discord/roles?parent=G1").await;
    assert_eq!(v["items"], json!([{ "id": "21", "label": "Maintainers", "key": "Maintainers", "color": "#4c8dff", "icon": "role" }]));

    // Members: listed by user id, searched at Discord, stored ids one by one; bots left out.
    let v = w.lookup("discord/members?limit=2").await;
    assert_eq!(v["items"], json!([{ "id": "42", "label": "Ada", "key": "ada", "hint": "@ada", "avatar": "https://cdn.discordapp.com/avatars/42/abc.png?size=64", "icon": "user" }]));
    assert_eq!(v["next"], "43", "a full page goes on after its last member");
    let _ = w.lookup("discord/members?limit=2&cursor=43").await;
    let listed = w.queries("discord/guilds/G1/members");
    assert_eq!((listed[0]["limit"].as_str(), listed[0].get("after"), listed[1]["after"].as_str()), ("2", None, "43"));
    assert_eq!(labels(&w.lookup("discord/members?q=%40ad").await), ["Ada"]);
    let search = w.queries("members/search");
    assert_eq!((search[0]["query"].as_str(), search[0]["limit"].as_str()), ("ad", "50"));
    assert_eq!(labels(&w.lookup("discord/members?ids=42,not-an-id").await), ["Ada"]);
    assert_eq!(w.queries("discord/guilds/G1/members/42").len(), 1);

    // Only servers the owner installed roll in: never one a caller names.
    let (s, _) = w.a.req("GET", "/v1/code/agents/acme/lookup/discord/members?parent=999", None, Some(&w.owner)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(!w.mock.calls.lock().iter().any(|c| c.0.contains("/guilds/999")));

    // Without the Server Members Intent, said; a rate limit holds Discord off.
    *w.mock.fail.lock() = Some("50001");
    let v = w.lookup("discord/members?q=gr").await;
    assert_eq!(v["problem"]["code"], "unavailable", "{v}");
    assert!(v["problem"]["message"].as_str().unwrap().contains("Members Intent"));
    *w.mock.fail.lock() = Some("429");
    assert_eq!(w.lookup("discord/members?q=li").await["problem"]["code"], "rate_limited");
    let calls = w.mock.calls.lock().len();
    assert_eq!(w.lookup("discord/members?q=lin").await["problem"]["code"], "rate_limited");
    assert_eq!(w.mock.calls.lock().len(), calls);

    // Removing the server drops its cached rows and its cooling off.
    *w.mock.fail.lock() = None;
    let (s, _) = w.a.req("DELETE", &format!("/v1/code/agents/acme/integrations/discord/{install}"), None, Some(&w.owner)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(w.lookup("discord/channels").await["problem"]["code"], "not_connected");
}

/// Another product's card (docs/code/chatops.md, "Other products' cards": roll apps' waiting
/// deploys): a press reaches the product only from a member of the install whose chat identity
/// they linked to their roll account themselves, signed in, with the link roll gave them alone.
/// A link is a standing credential: it takes a session that proved who it is lately, the account
/// is mailed, it's recorded with the install and chat user, and an account has one chat user an
/// install. In Discord, what the product says is a follow-up only the person sees. A person cut
/// off has every chat user of theirs unlinked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_products_card_is_pressed_by_a_linked_member() {
    use code_control::chatops::product::{ChatAccounts, ChatLinkEvent, ProductButton, ProductCard, ProductPress};
    let w = world().await;
    let install = w.install("T1").await;
    let (people, recorded) = (Arc::new(common::People::default()), Arc::new(Mutex::new(Vec::<ChatLinkEvent>::new())));
    w.a.code.set_chat_accounts(ChatAccounts {
        sessions: people.clone(),
        record: Arc::new({
            let recorded = recorded.clone();
            move |e| recorded.lock().push(e)
        }),
    });
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ProductPress>();
    w.a.code.on_product_press(
        "apps",
        Arc::new(move |p| {
            let tx = tx.clone();
            Box::pin(async move {
                let _ = tx.send(p);
                Ok(Some("approved".to_string()))
            })
        }),
    );
    let card = ProductCard {
        product: "apps".into(),
        title: "web in production: built and waiting to go live".into(),
        detail: "The deployment is healthy beside the live one.".into(),
        buttons: vec![ProductButton { label: "Approve".into(), value: "crd_1.approve".into(), danger: false, primary: true }],
        decided: None,
    };
    let ts = w.a.code.post_product_card(&install, "C9", &card).await.unwrap();
    let posted = w.mock.calls_to("chat.postMessage");
    let approve = posted.last().unwrap()["blocks"].as_array().unwrap().iter().flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default()).find(|e| e["text"]["text"] == "Approve").expect("an Approve button");
    assert_eq!(approve["value"], "p:apps:crd_1.approve");
    let press = |user: &str, n: u32| {
        let payload = json!({
            "type": "block_actions", "team": { "id": "T1" }, "user": { "id": user, "username": "ada" }, "channel": { "id": "C9" },
            "message": { "ts": ts }, "container": { "type": "message" }, "trigger_id": format!("trig-{user}-{n}"),
            "actions": [{ "type": "button", "action_id": approve["action_id"], "block_id": "roll.choices", "value": approve["value"] }], "state": { "values": {} }
        });
        signed("/v1/code/chat/slack/interactions", &form(&[("payload", &payload.to_string())]), "application/x-www-form-urlencoded", now_s())
    };
    let told = |user: &str| w.mock.calls_to("chat.postEphemeral").into_iter().filter(|c| c["user"] == user).map(|c| c["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();

    // Someone the install doesn't allow: nothing, and they're told.
    assert_eq!(send(&w.a, press("UEVE", 1)).await.0, StatusCode::OK);
    until("the stranger's notice", || !told("UEVE").is_empty()).await;
    assert!(!told("UEVE")[0].contains("chat-link"), "no link for someone who may not press: {:?}", told("UEVE"));

    // A member roll doesn't know yet: a link, to them alone, that works once.
    assert_eq!(send(&w.a, press("UADA", 1)).await.0, StatusCode::OK);
    until("the member's link", || !told("UADA").is_empty()).await;
    tokio::time::timeout(Duration::from_millis(300), rx.recv()).await.expect_err("no press before the account is linked");
    let text = told("UADA").remove(0);
    let link_code = text.split("chat-link?code=").nth(1).expect("a link").split_whitespace().next().unwrap().to_string();
    let person = |user: &str, session: &str| roll_auth::SignedIn { user: user.into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: session.into() };
    let link_with = |code: &str, who: Option<roll_auth::SignedIn>| {
        let mut req = Request::post("/v1/code/chat/links").header("content-type", "application/json").body(Body::from(json!({ "code": code }).to_string())).unwrap();
        if let Some(who) = who {
            req.extensions_mut().insert(who);
        }
        req
    };
    let link = |who: Option<roll_auth::SignedIn>| link_with(&link_code, who);
    assert_eq!(send(&w.a, link(None)).await.0, StatusCode::FORBIDDEN, "only a signed-in person links");
    let mut look = Request::get(format!("/v1/code/chat/link-codes/{link_code}")).body(Body::empty()).unwrap();
    look.extensions_mut().insert(person("usr_ada", "ses_1"));
    let (s, v) = send(&w.a, look).await;
    assert_eq!((s, v["team"].as_str(), v["user"].as_str()), (StatusCode::OK, Some("Acme"), Some("UADA")), "what it links is shown first: {v}");
    // A session that didn't prove who it is lately links nothing (a stolen cookie, an unlocked
    // browser), and the link still works after they confirm it's them.
    let (s, v) = send(&w.a, link(Some(person("usr_ada", "ses_old")))).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{v}");
    let (s, made) = send(&w.a, link(Some(person("usr_ada", "ses_1")))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    assert_eq!(send(&w.a, link(Some(person("usr_eve", "ses_1")))).await.0, StatusCode::NOT_FOUND, "a link works once");
    // The account is mailed, and the link is recorded with the install and the chat user.
    until("the account's mail", || !people.mailed.lock().is_empty()).await;
    let (to, _, text) = people.mailed.lock()[0].clone();
    assert!(to == "usr_ada" && text.contains("UADA") && text.contains("Acme") && !text.contains(&link_code), "{text}");
    let e = recorded.lock()[0].clone();
    assert_eq!((e.action, e.account.as_str(), e.install.as_str(), e.chat_user.as_str(), e.link.as_str()), ("chat.link", "usr_ada", install.as_str(), "UADA", made["id"].as_str().unwrap()));
    // One chat user an install for an account: another member's link isn't hers to confirm until
    // she unlinks the first.
    assert_eq!(w.a.req("PATCH", &format!("/v1/code/agents/acme/integrations/slack/{install}"), Some(json!({ "members": ["UADA", "UBOB"] })), Some(&w.owner)).await.0, StatusCode::OK);
    assert_eq!(send(&w.a, press("UBOB", 1)).await.0, StatusCode::OK);
    until("the second member's link", || !told("UBOB").is_empty()).await;
    let second = told("UBOB").remove(0).split("chat-link?code=").nth(1).expect("a link").split_whitespace().next().unwrap().to_string();
    let (s, v) = send(&w.a, link_with(&second, Some(person("usr_ada", "ses_1")))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    // Linked: the press is the product's, as that person.
    assert_eq!(send(&w.a, press("UADA", 2)).await.0, StatusCode::OK);
    let p = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
    assert_eq!((p.value.as_str(), p.person.as_str(), p.install.as_str(), p.mention.as_str()), ("crd_1.approve", "usr_ada", install.as_str(), "<@UADA>"));
    assert_eq!(p.user, "UADA", "the chat user, for the product's audit trail");
    until("what the product said", || told("UADA").iter().any(|t| t == "approved")).await;
    tokio::time::timeout(Duration::from_millis(200), rx.recv()).await.expect_err("one press, once");

    // In Discord a press is acknowledged before the product answers, so what it says (a refusal)
    // goes after it, through the interaction's token, to the person alone.
    let server = w.install_discord().await;
    assert_eq!(w.a.req("PATCH", &format!("/v1/code/agents/acme/integrations/discord/{server}"), Some(json!({ "members": ["42"] })), Some(&w.owner)).await.0, StatusCode::OK);
    let component = |id: &str| {
        let body = json!({ "type": 3, "id": id, "application_id": "app1", "token": format!("tok-{id}"), "guild_id": "G1", "channel_id": "C9",
            "member": { "user": { "id": "42", "username": "ada" } }, "message": { "id": "m1", "channel_id": "C9", "content": "" },
            "data": { "custom_id": "p:apps:crd_1.approve", "component_type": 2 } })
        .to_string();
        let ts = now_s().to_string();
        Request::post("/v1/code/chat/discord/interactions")
            .header("content-type", "application/json")
            .header("x-signature-timestamp", &ts)
            .header("x-signature-ed25519", w.discord.sign(&ts, body.as_bytes()))
            .body(Body::from(body))
            .unwrap()
    };
    let (_, v) = send(&w.a, component("d1")).await;
    assert_eq!(v["data"]["flags"], 64, "the link, to them alone: {v}");
    let code = v["data"]["content"].as_str().unwrap().split("chat-link?code=").nth(1).expect("a link").split_whitespace().next().unwrap().to_string();
    assert_eq!(send(&w.a, link_with(&code, Some(person("usr_ada", "ses_1")))).await.0, StatusCode::CREATED, "another install's chat user is hers too");
    send(&w.a, component("d2")).await;
    let p = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
    assert_eq!((p.person.as_str(), p.platform, p.user.as_str()), ("usr_ada", "discord", "42"));
    until("the follow-up", || !w.mock.calls_to("/webhooks/app1/tok-d2").is_empty()).await;
    let said = w.mock.calls_to("/webhooks/app1/tok-d2").remove(0);
    assert_eq!((said["content"].as_str(), said["flags"].as_u64()), (Some("approved"), Some(64)), "{said}");

    // An admin cuts her off (docs/permissions.md, "Cutting a person off"): both chat users are
    // unlinked, recorded as the admin's doing, and her next press reaches nothing.
    assert_eq!(w.a.code.end_chat_links("usr_ada", "usr_root").unwrap(), 2);
    assert!(recorded.lock().iter().filter(|e| e.action == "chat.unlink").all(|e| e.by.as_deref() == Some("usr_root") && e.account == "usr_ada"));
    let before = told("UADA").len();
    assert_eq!(send(&w.a, press("UADA", 3)).await.0, StatusCode::OK);
    until("the unlinked member's new link", || told("UADA").len() > before).await;
    assert!(told("UADA").last().unwrap().contains("chat-link?code="), "{:?}", told("UADA"));
    tokio::time::timeout(Duration::from_millis(300), rx.recv()).await.expect_err("no press after the cut-off");
    assert_eq!(w.a.code.end_chat_links("usr_ada", "usr_root").unwrap(), 0, "a second call unlinks none");
}

/// ada (`usr_ada`, her code owner the second) writes acme's repos.
struct Reach(String, String);

impl code_control::OrgReach for Reach {
    fn orgs(&self, user: &str) -> Result<code_control::Orgs, String> {
        let access = code_control::OrgAccess { repos: Some(code_control::RepoPermission::Write), manages: false };
        let acme = std::collections::BTreeMap::from([(self.0.clone(), access)]);
        Ok(if user == "usr_ada" { code_control::Orgs(Arc::new(acme)) } else { code_control::Orgs::default() })
    }
    fn orgs_of_owner(&self, code_owner: &str) -> Result<code_control::Orgs, String> {
        if code_owner == self.1 { self.orgs("usr_ada") } else { Ok(code_control::Orgs::default()) }
    }
    fn people(&self, _: &str, _: bool, _: usize) -> Result<code_control::OrgPeople, String> {
        Ok(code_control::OrgPeople { count: 0, members: vec![] })
    }
}

/// docs/code/chatops.md, "Asking a bot": `@bot …` in Slack opens a chat session with acme's bot as
/// the member who wrote it (their linked roll account, acme's member), a reply in that thread is
/// a message to it as whoever wrote the reply, and each turn's report comes back to the thread.
/// Someone the install doesn't allow, and a member roll can't tie to an account yet, start
/// nothing.
#[tokio::test]
async fn a_slack_mention_of_a_bot_starts_a_turn() {
    use code_control::chatops::product::ChatAccounts;
    let w = world().await;
    let install = w.install("T1").await;
    let ada = w.a.code.create_user_owner("ada", "Ada").unwrap().unwrap();
    w.a.code.set_org_reach(Arc::new(Reach(w.owner_id.clone(), ada.clone())));
    let people = Arc::new(common::People::default());
    w.a.code.set_chat_accounts(ChatAccounts { sessions: people.clone(), record: Arc::new(|_| {}) });
    let (s, v) = w.a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, v) = w.a.req("PUT", "/v1/code/agents/acme/bots/bot/access", Some(json!([{ "repo": "acme/web", "level": "write" }])), Some(ADMIN)).await;
    assert!(s.is_success(), "{v}");
    let said = |id: &str, user: &str, text: &str, thread: Option<&str>, ts: &str| {
        let kind = if text.contains("<@UBOT>") { "app_mention" } else { "message" };
        let body = json!({ "type": "event_callback", "team_id": "T1", "event_id": id, "event_time": 1,
            "event": { "type": kind, "user": user, "channel": "C1", "text": text, "ts": ts, "thread_ts": thread } })
        .to_string();
        signed("/v1/code/chat/slack/events", &body, "application/json", now_s())
    };
    let told = |user: &str| w.mock.calls_to("chat.postEphemeral").into_iter().filter(|c| c["user"] == user).map(|c| c["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
    let sessions = || w.a.code.db.sql().query("SELECT id FROM bot_sessions", code_sql::params![], |r| r.get::<_, String>(0)).unwrap();
    let turns = |s: &str| w.a.code.db.sql().query("SELECT asked_by, message FROM bot_turns WHERE session_id = ? ORDER BY seq", [s], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))).unwrap();

    // Someone the install doesn't allow: nothing, and they're told.
    assert_eq!(send(&w.a, said("Ev1", "UEVE", "<@UBOT> @bot look at the login page", None, "1.1")).await.0, StatusCode::OK);
    until("the stranger's notice", || !told("UEVE").is_empty()).await;
    // A member roll doesn't know yet: a link to their account, to them alone, and no session.
    assert_eq!(send(&w.a, said("Ev2", "UADA", "<@UBOT> @bot look at the login page", None, "1.2")).await.0, StatusCode::OK);
    until("the member's link", || !told("UADA").is_empty()).await;
    assert!(told("UADA")[0].contains("chat-link?code="), "{:?}", told("UADA"));
    assert!(sessions().is_empty());

    // Linked (as the product cards' test does it, by the person signed in): the mention is a
    // message in ada's chat with the bot, as acme's member, and its report comes back to the thread.
    w.a.code.db.sql().execute("INSERT INTO chat_people (id, install_id, user_id, account, linked_at) VALUES ('chl_1', ?, 'UADA', 'usr_ada', 0)", [install.as_str()]).unwrap();
    people.owners.lock().insert("usr_ada".into(), ada.clone());
    assert_eq!(send(&w.a, said("Ev3", "UADA", "<@UBOT> @bot look at the login page", None, "1.3")).await.0, StatusCode::OK);
    until("the session", || sessions().len() == 1 || told("UADA").len() > 1 || chatops::actions(&w.a.code).iter().any(|a| a.0.ends_with("Ev3") && a.2 != "pending")).await;
    assert_eq!(sessions().len(), 1, "{:?} {:?}", told("UADA"), chatops::actions(&w.a.code));
    let session = sessions().remove(0);
    let t = turns(&session);
    assert_eq!((t[0].0.as_deref(), t[0].1.contains("@bot look at the login page")), (Some(ada.as_str()), true), "asked as ada: {t:?}");
    let reported = || w.mock.calls_to("chat.postMessage").into_iter().filter(|m| m["thread_ts"] == "1.3").collect::<Vec<_>>();
    until("the bot’s report", || !reported().is_empty()).await;
    let report = reported().remove(0);
    let text = report["text"].as_str().unwrap();
    assert!(text.starts_with("*@bot*: ") && text.ends_with("/dashboard/bots/acme/bot"), "{text}");

    // A reply in the thread is a message in the chat of whoever wrote it; the same reply
    // delivered twice (its mention and its message) is one.
    send(&w.a, said("Ev4", "UADA", "<@UBOT> and the signup page", Some("1.3"), "1.4")).await;
    send(&w.a, said("Ev5", "UADA", "<@UBOT> and the signup page", Some("1.3"), "1.4")).await;
    until("the reply's turn", || turns(&session).len() == 2 || told("UADA").len() > 1).await;
    let t = turns(&session);
    assert!(t.len() == 2 && t[1].0.as_deref() == Some(ada.as_str()) && t[1].1.contains("signup"), "{t:?} {:?}", told("UADA"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(turns(&session).len(), 2, "one reply, once");
}

// ── Rollie: Slack's agent conversation ──

/// acme's machine, a fake daemon with Claude, as the bot's home: it starts a bot's run on
/// `bot.start` (thread `thr_bot1`, its runs numbered), ends one on `run.interrupt`, and sends what
/// the test hands it. The commands it got, in order.
struct FakeHome {
    commands: Arc<Mutex<Vec<agent_proto::Command>>>,
    out: tokio::sync::mpsc::UnboundedSender<Vec<Value>>,
}

fn thread_record(status: &str, run: Option<&str>, runs: u32) -> Value {
    json!({
        "kind": "thread", "id": "thr_bot1", "project": "prj_web", "title": "bot", "provider": "claude", "model": null,
        "runtime_mode": "auto_edit", "interaction_mode": "default", "cwd": "/src/web", "status": status,
        "active_run": run, "run_count": runs, "pending_requests": 0, "created_at": 1, "updated_at": 1
    })
}

fn run_record(ordinal: u32, status: &str) -> Value {
    json!({ "kind": "run", "id": format!("run_{ordinal}"), "thread": "thr_bot1", "ordinal": ordinal, "provider": "claude", "model": null, "status": status, "prompt": "p", "requested_at": 1 })
}

impl FakeHome {
    async fn start(w: &World, url: &str) -> FakeHome {
        use agent_proto::{Command, ProviderId, ProviderInfo};
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let (s, v) = w.a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "home" })), Some(&w.owner)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let (machine, token) = (v["machine"]["id"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string());
        let mut req = format!("{}/v1/code/agents/connect", url.replace("http://", "ws://")).into_client_request().unwrap();
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let (mut tx, mut rx) = ws.split();
        let mut info = common::daemon::info();
        info.seal_key = Some("A".repeat(43));
        info.providers = vec![ProviderInfo::new(ProviderId("claude".into()), "Claude".into(), Default::default())];
        tx.send(Message::text(serde_json::to_string(&DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info }).unwrap())).await.unwrap();
        let commands: Arc<Mutex<Vec<Command>>> = Arc::default();
        let (out, mut outq) = tokio::sync::mpsc::unbounded_channel::<Vec<Value>>();
        let project = json!({ "kind": "project", "id": "prj_web", "name": "web", "path": "/src/web", "repo": { "owner": "acme", "repo": "web" }, "created_at": 1, "updated_at": 1 });
        out.send(vec![project]).unwrap();
        let got = commands.clone();
        tokio::spawn(async move {
            let (seq, mut runs) = (AtomicU64::new(10), 0u32);
            let frame = |es: Vec<Value>| {
                let items = es.into_iter().map(|e| Stamped { seq: seq.fetch_add(1, Ordering::SeqCst), entity: serde_json::from_value::<Entity>(e).unwrap() }).collect();
                Message::text(serde_json::to_string(&DaemonFrame::Entities { items }).unwrap())
            };
            loop {
                tokio::select! {
                    es = outq.recv() => match es {
                        Some(es) => if tx.send(frame(es)).await.is_err() { return },
                        None => return,
                    },
                    m = rx.next() => {
                        let Some(Ok(Message::Text(t))) = m else {
                            if m.is_none() { return }
                            continue;
                        };
                        let reply = match serde_json::from_str::<RelayFrame>(t.as_str()) {
                            Ok(RelayFrame::Command { id, command, .. }) => {
                                got.lock().push((*command).clone());
                                let (records, result) = match &*command {
                                    Command::BotStart { .. } => {
                                        runs += 1;
                                        let r = format!("run_{runs}");
                                        (vec![thread_record("running", Some(&r), runs), run_record(runs, "running")], Reply::Created { id: "thr_bot1".into() })
                                    }
                                    Command::RunInterrupt { .. } => (vec![run_record(runs, "interrupted"), thread_record("idle", None, runs)], Reply::Ok),
                                    _ => (vec![], Reply::Ok),
                                };
                                // As a daemon does: a command's records are on the link before its reply.
                                if !records.is_empty() && tx.send(frame(records)).await.is_err() { return }
                                DaemonFrame::Reply { id, result }
                            }
                            _ => DaemonFrame::Pong,
                        };
                        if tx.send(Message::text(serde_json::to_string(&reply).unwrap())).await.is_err() { return }
                    }
                }
            }
        });
        for _ in 0..2400 {
            let (_, v) = w.a.req("GET", "/v1/code/agents/acme/machines", None, Some(&w.owner)).await;
            if v.as_array().unwrap().iter().any(|m| m["id"] == machine.as_str() && m["online"] == true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (s, v) = w.a.req("PATCH", "/v1/code/agents/acme/bots/bot", Some(json!({ "home": { "kind": "machine", "id": machine }, "credential": "owner_plan" })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        FakeHome { commands, out }
    }

    /// The `n`th `bot.start`'s turn token (1-based), once it's come.
    async fn started(&self, n: usize) -> String {
        let mut token = None;
        soon(&format!("bot.start #{n}"), || {
            token = self.commands.lock().iter().filter_map(|c| match c {
                agent_proto::Command::BotStart { mcp, .. } => Some(mcp.headers["Authorization"].trim_start_matches("Bearer ").to_string()),
                _ => None,
            }).nth(n - 1);
            token.is_some()
        })
        .await;
        token.unwrap()
    }

    /// The run's words so far (one node of run `run`, its text growing).
    fn says(&self, run: u32, text: &str) {
        let node = json!({ "kind": "node", "id": format!("nod_{run}"), "thread": "thr_bot1", "run": format!("run_{run}"), "ordinal": 1, "status": "running", "started_at": 1000, "body": { "type": "message", "text": text } });
        self.out.send(vec![node]).unwrap();
    }

    fn finish(&self, run: u32) {
        self.out.send(vec![run_record(run, "completed"), thread_record("idle", None, run)]).unwrap();
    }
}

/// Like `until`, with the patience of a follower that looks every second and a half (and the
/// action queue's poll, as a node's worker runs it).
async fn soon<F: FnMut() -> bool>(what: &str, mut f: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// docs/code/chatops.md, "Rollie": a linked member's message in Rollie's conversation (the DM's
/// thread) is a message in their chat with the bot it names, as them. The conversation is
/// `processing` at once, named after the bot and the message, the run's words stream into it
/// (escaped: they mention nobody) and the stream stops with the report and `active`. A title the
/// person gives it stays theirs; a later message goes on in the same chat, and Slack's stop
/// button stops that turn as the person, leaving the conversation `active`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rollie_streams_a_bots_answer_and_stops_it() {
    use code_control::chatops::product::ChatAccounts;
    let w = world().await;
    let install = w.install("T1").await;
    let ada = w.a.code.create_user_owner("ada", "Ada").unwrap().unwrap();
    w.a.code.set_org_reach(Arc::new(Reach(w.owner_id.clone(), ada.clone())));
    let people = Arc::new(common::People::default());
    w.a.code.set_chat_accounts(ChatAccounts { sessions: people.clone(), record: Arc::new(|_| {}) });
    w.a.code.db.sql().execute("INSERT INTO chat_people (id, install_id, user_id, account, linked_at) VALUES ('chl_1', ?, 'UADA', 'usr_ada', 0)", [install.as_str()]).unwrap();
    people.owners.lock().insert("usr_ada".into(), ada.clone());
    let (s, v) = w.a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, v) = w.a.req("PUT", "/v1/code/agents/acme/bots/bot/access", Some(json!([{ "repo": "acme/web", "level": "write" }])), Some(ADMIN)).await;
    assert!(s.is_success(), "{v}");
    w.a.code.automations.set_tick(Duration::from_millis(50));
    let url = w.a.serve().await;
    let home = FakeHome::start(&w, &url).await;
    let event = |id: &str, e: Value| {
        let body = json!({ "type": "event_callback", "team_id": "T1", "event_id": id, "event_time": 1, "event": e }).to_string();
        signed("/v1/code/chat/slack/events", &body, "application/json", now_s())
    };
    let dm = |id: &str, text: &str, ts: &str, thread: Option<&str>| {
        event(id, json!({ "type": "message", "channel_type": "im", "user": "UADA", "channel": "D1", "text": text, "ts": ts, "thread_ts": thread }))
    };
    let statuses = || w.mock.calls_to("agents.sessions.setStatus").into_iter().filter(|c| c["channel_id"] == "D1" && c["thread_ts"] == "2.1").map(|c| c["status"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
    let streamed = || w.mock.calls_to("chat.startStream").into_iter().chain(w.mock.calls_to("chat.appendStream")).flat_map(|c| c["chunks"].as_array().cloned().unwrap_or_default()).filter_map(|c| c["text"].as_str().map(str::to_string)).collect::<String>();
    let turns = || w.a.code.db.sql().query("SELECT state FROM bot_turns ORDER BY created_at, seq", code_sql::params![], |r| r.get::<_, String>(0)).unwrap();

    assert_eq!(send(&w.a, dm("Ev1", "@bot what does the login page do?", "2.1", None)).await.0, StatusCode::OK);
    soon("processing", || statuses().first().map(String::as_str) == Some("processing")).await;
    let token = home.started(1).await;
    let renamed = w.mock.calls_to("agents.sessions.rename");
    assert_eq!(renamed.len(), 1, "{renamed:?}");
    assert_eq!((renamed[0]["thread_ts"].as_str(), renamed[0]["title"].as_str()), (Some("2.1"), Some("@bot · @bot what does the login page do?")));
    let start = w.mock.calls_to("chat.startStream");
    assert!(start.is_empty(), "nothing said yet: {start:?}");

    // The run's words, as the mirror shows them grow: streamed into the conversation, escaped.
    home.says(1, "It checks the session <@UEVE> & ");
    soon("the stream", || streamed().contains("It checks the session &lt;@UEVE&gt; &amp; ")).await;
    let start = w.mock.calls_to("chat.startStream");
    assert_eq!((start.len(), start[0]["channel"].as_str(), start[0]["thread_ts"].as_str()), (1, Some("D1"), Some("2.1")), "{start:?}");
    home.says(1, "It checks the session <@UEVE> & then redirects.");
    soon("the rest", || streamed().ends_with("then redirects.")).await;
    assert_eq!(w.mock.calls_to("chat.startStream").len(), 1, "one message");

    // The bot reports and its run ends: the stream stops with the link to the chat, and the
    // conversation is ready.
    let (session,): (String,) = w.a.code.db.sql().query_row("SELECT id FROM bot_sessions", code_sql::params![], |r| Ok((r.get(0)?,))).unwrap();
    let (s, v) = w.a.req("POST", &format!("/v1/code/agents/acme/bots/bot/sessions/{session}/report"), Some(json!({ "status": "done", "summary": "It checks the session <@UEVE> & then redirects." })), Some(&token)).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    home.finish(1);
    soon("the stream's end", || !w.mock.calls_to("chat.stopStream").is_empty() && statuses().last().map(String::as_str) == Some("active")).await;
    let stop = w.mock.calls_to("chat.stopStream");
    assert_eq!(stop[0]["session_status"], "active", "{stop:?}");
    assert!(streamed().contains("/dashboard/bots/acme/bot"), "{}", streamed());
    assert_eq!(streamed().matches("then redirects.").count(), 1, "the summary the bot already wrote isn't said twice: {}", streamed());
    assert_eq!(turns(), ["done"]);

    // Ada names the conversation: roll keeps her title.
    let titled = json!({ "type": "agent_session_title_changed", "title": "Login", "previous_title": "x", "user": "UADA", "channel": "D1", "thread_ts": "2.1" });
    assert_eq!(send(&w.a, event("Ev2", titled)).await.0, StatusCode::OK);
    soon("her title kept", || w.a.code.db.sql().query_row("SELECT kept FROM chat_agent_threads WHERE thread_ts = '2.1'", code_sql::params![], |r| r.get::<_, i64>(0)).unwrap() == 1).await;

    // A reply in the conversation goes on in her chat; Slack's stop button stops it.
    assert_eq!(send(&w.a, dm("Ev3", "and the signup page?", "2.2", Some("2.1"))).await.0, StatusCode::OK);
    home.started(2).await;
    soon("the second turn running", || turns().get(1).is_some_and(|t| t == "running")).await;
    let before = statuses().len();
    let stopped = json!({ "type": "agent_session_stopped", "user": "UADA", "channel": "D1", "thread_ts": "2.1", "streaming_message_ts": [], "event_ts": "3.1" });
    assert_eq!(send(&w.a, event("Ev4", stopped)).await.0, StatusCode::OK);
    soon("the run interrupted", || home.commands.lock().iter().any(|c| matches!(c, agent_proto::Command::RunInterrupt { .. }))).await;
    soon("the second turn stopped, the conversation ready", || turns().get(1).is_some_and(|t| t == "stopped") && statuses().len() > before && statuses().last().map(String::as_str) == Some("active")).await;
    assert_eq!(w.mock.calls_to("agents.sessions.rename").len(), 1, "named once");
}
