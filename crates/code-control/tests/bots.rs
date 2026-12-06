//! roll bots (docs/code/bots.md §13): bots as records, the bot caller's rights, comments, what a
//! mention does (slices 1 and 2), and turns on a daemon (slice 3: a fake home speaking the relay
//! protocol over a real WebSocket, the bot reporting with its turn's own token).

mod common;

use agent_proto::{Command, DaemonFrame, Entity, ProviderId, ProviderInfo, RelayFrame, Reply, Stamped};
use axum::http::StatusCode;
use code_control::{OrgAccess, OrgPeople, OrgPerson, OrgReach, Orgs, RepoPermission};
use common::{App, app};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// The admin's token: the daemon is locked, so a token is who it says.
const A: Option<&str> = Some("root");

/// Who reaches which org, keyed by account (`usr_…`) and by the person's roll code owner.
#[derive(Default)]
struct Reach {
    by_user: Mutex<BTreeMap<String, Orgs>>,
    owner_user: Mutex<BTreeMap<String, String>>,
}

impl OrgReach for Reach {
    fn orgs(&self, user: &str) -> Result<Orgs, String> {
        Ok(self.by_user.lock().unwrap().get(user).cloned().unwrap_or_default())
    }
    fn orgs_of_owner(&self, code_owner: &str) -> Result<Orgs, String> {
        let user = self.owner_user.lock().unwrap().get(code_owner).cloned();
        user.map_or(Ok(Orgs::default()), |u| self.orgs(&u))
    }
    fn people(&self, code_owner: &str, _all: bool, _limit: usize) -> Result<OrgPeople, String> {
        let by_user = self.by_user.lock().unwrap();
        let members: Vec<OrgPerson> = self
            .owner_user
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, u)| by_user.get(*u).is_some_and(|o| o.get(code_owner).is_some()))
            .map(|(owner, _)| OrgPerson { code_owner: owner.clone(), owner: false })
            .collect();
        Ok(OrgPeople { count: members.len() as u64, members })
    }
}

/// acme (an org) with ana (writes its repos) and bo (reads them), the repos `acme/web`,
/// `acme/infra` and `ana/notes` (all private), and acme's bot `rev`, which may write web and
/// read infra.
struct World {
    a: App,
    reach: Arc<Reach>,
    acme: String,
    ids: BTreeMap<&'static str, String>,
}

async fn world() -> World {
    let a = app(A);
    let reach = Arc::new(Reach::default());
    let acme = a.code.create_org_owner("acme", "Acme").unwrap();
    let mut ids = BTreeMap::new();
    for (name, display) in [("ana", "Ana"), ("bo", "Bo")] {
        let id = a.code.create_user_owner(name, display).unwrap().unwrap();
        reach.owner_user.lock().unwrap().insert(id.clone(), format!("usr_{name}"));
        ids.insert(name, id);
    }
    a.code.set_org_reach(reach.clone());
    let w = World { a, reach, acme, ids };
    w.set("ana", RepoPermission::Write);
    w.set("bo", RepoPermission::Read);
    for (owner, name) in [("acme", "web"), ("acme", "infra"), ("ana", "notes")] {
        let (s, v) = w.a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name, "visibility": "private" })), A).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let files = json!({ "README.md": { "content": "# hi\n" } });
        let (s, v) = w.a.req("POST", &format!("/v1/code/repos/{owner}/{name}/land"), Some(json!({ "message": "init", "files": files })), A).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    let body = json!({ "handle": "rev", "display_name": "Rev", "provider": "claude", "home": { "kind": "sandbox" }, "instructions": "Review carefully.",
        "access": [{ "repo": "acme/web", "level": "write" }, { "repo": "acme/infra", "level": "read" }] });
    let (s, v) = w.a.req("POST", "/v1/code/agents/acme/bots", Some(body), A).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!((v["handle"].as_str(), v["personal"].as_bool(), v["instructions_rev"].as_i64(), v["display"].as_str()), (Some("rev"), Some(false), Some(1), Some("done")), "{v}");
    w
}

impl World {
    /// What `user` may do to acme's repos, from their next request on.
    fn set(&self, user: &str, repos: RepoPermission) {
        let orgs = Orgs(Arc::new(BTreeMap::from([(self.acme.clone(), OrgAccess { repos: Some(repos), manages: false })])));
        self.reach.by_user.lock().unwrap().insert(format!("usr_{user}"), orgs);
    }

    /// A request as `user`, signed in.
    async fn as_person(&self, user: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{user}"), handle: user.into(), admin: false, code_owner: Some(self.ids[user].clone()), session: format!("ses_{user}") });
        let r = self.a.send(req).await;
        let s = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        (s, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// A change in `repo` (made by the admin): its id.
    async fn change(&self, repo: &str) -> String {
        let (s, c) = self.a.req("POST", &format!("/v1/code/repos/{repo}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "c.txt": { "content": "c\n" } } })), A).await;
        assert_eq!(s, StatusCode::CREATED, "{c}");
        c["id"].as_str().unwrap().to_string()
    }

    /// The bot sessions on a change, as the admin sees them.
    async fn sessions(&self, change: &str) -> Vec<Value> {
        self.a.req("GET", &format!("/v1/code/changes/{change}/bot-sessions"), None, A).await.1.as_array().unwrap().clone()
    }

    fn inbox(&self) -> i64 {
        self.a.code.db.sql().query_row("SELECT COUNT(*) FROM bot_inbox WHERE kind = ?", ["mention"], |r| r.get::<_, i64>(0)).unwrap()
    }

    /// A token of `owner` named `name`, made by the admin.
    async fn token(&self, owner: &str, name: &str) -> String {
        let (s, t) = self.a.req("POST", &format!("/v1/code/owners/{owner}/tokens"), Some(json!({ "name": name })), A).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        t["token"].as_str().unwrap().to_string()
    }
}

/// §4.1: a bot acts at the least of its own access, its turn's asker's rights now and, for a
/// personal bot, its person's, read on every request. Its turn token reaches only what all of
/// them allow; lowering the asker lowers the token on its next request; a personal bot can't be
/// given more than its person has.
#[tokio::test]
async fn a_bots_rights_are_the_least_of_its_own_and_its_askers() {
    let w = world().await;
    let change = w.change("acme/web").await;
    let (s, c) = w.as_person("ana", "POST", &format!("/v1/code/changes/{change}/comments"), Some(json!({ "body": "@rev have a look" }))).await;
    assert_eq!((s, c["acks"].as_array().map(Vec::len)), (StatusCode::CREATED, Some(1)), "{c}");
    let session = &w.sessions(&change).await[0];
    let (_, full) = w.a.req("GET", &format!("/v1/code/agents/acme/bots/rev/sessions/{}", session["id"].as_str().unwrap()), None, A).await;
    let turn = full["turns"][0]["id"].as_str().unwrap().to_string();
    assert_eq!((full["turns"][0]["principal"].as_str(), full["turns"][0]["state"].as_str()), (Some("ana"), Some("queued")), "{full}");
    let token = w.a.code.mint_turn_token(&turn, i64::MAX).unwrap();
    let t = Some(token.as_str());
    let work = |repo: &str| format!("/v1/code/repos/{repo}/work");
    let new_work = || Some(json!({ "title": "found a flake" }));

    // Its own access (write web, read infra) within Ana's (write both): write web, read infra.
    assert_eq!(w.a.req("POST", &work("acme/web"), new_work(), t).await.0, StatusCode::CREATED);
    assert_eq!(w.a.req("GET", "/v1/code/repos/acme/infra", None, t).await.0, StatusCode::OK);
    assert_eq!(w.a.req("POST", &work("acme/infra"), new_work(), t).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.a.req("GET", "/v1/code/repos/ana/notes", None, t).await.0, StatusCode::NOT_FOUND, "no access of its own");
    // It manages nothing, not even itself.
    assert_eq!(w.a.req("PATCH", "/v1/code/agents/acme/bots/rev", Some(json!({ "role": "boss" })), t).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "escape" })), t).await.0, StatusCode::FORBIDDEN);
    // Ana reads acme now: so does her turn's token, on its next request.
    w.set("ana", RepoPermission::Read);
    assert_eq!(w.a.req("POST", &work("acme/web"), new_work(), t).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.a.req("GET", "/v1/code/repos/acme/web", None, t).await.0, StatusCode::OK);
    w.set("ana", RepoPermission::Write);

    // Ana's own bot: it writes her notes and acme's web, as she does, and no more.
    let body = json!({ "handle": "scribe", "provider": "claude", "home": { "kind": "sandbox" }, "instructions": "",
        "access": [{ "repo": "ana/notes", "level": "write" }, { "repo": "acme/web", "level": "write" }] });
    let (s, v) = w.as_person("ana", "POST", "/v1/code/agents/ana/bots", Some(body)).await;
    assert_eq!((s, v["personal"].as_bool(), v["owner_user"].as_str()), (StatusCode::CREATED, Some(true), Some("ana")), "{v}");
    let scribe = w.token("ana", "agent:scribe").await;
    let s = Some(scribe.as_str());
    assert_eq!(w.a.req("POST", &work("ana/notes"), new_work(), s).await.0, StatusCode::CREATED);
    assert_eq!(w.a.req("POST", &work("acme/web"), new_work(), s).await.0, StatusCode::CREATED, "her rights in acme, through her bot");
    w.set("ana", RepoPermission::Read);
    assert_eq!(w.a.req("POST", &work("acme/web"), new_work(), s).await.0, StatusCode::FORBIDDEN, "her person reads acme now");
    // She can't give it more than she has.
    let (s, v) = w.as_person("ana", "PUT", "/v1/code/agents/ana/bots/scribe/access", Some(json!([{ "repo": "acme/infra", "level": "write" }]))).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("beyond_your_rights")), "{v}");
    // Nor can Bo, a member, change acme's bot; he sees it.
    assert_eq!(w.as_person("bo", "PATCH", "/v1/code/agents/acme/bots/rev", Some(json!({ "role": "x" }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.as_person("bo", "GET", "/v1/code/agents/acme/bots/rev", None).await.0, StatusCode::OK);
    assert_eq!(w.as_person("bo", "GET", "/v1/code/agents/ana/bots", None).await.0, StatusCode::NOT_FOUND, "not his");
}

/// §4.1: a token named `agent:<x>` is a bot's: made only when the bot exists (400 `no_bot`),
/// following it when it's renamed, and gone with it.
#[tokio::test]
async fn an_agent_token_needs_a_bot() {
    let w = world().await;
    let (s, v) = w.a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "agent:ghost" })), A).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("no_bot")), "{v}");
    let token = w.token("acme", "agent:REV").await;
    let t = Some(token.as_str());
    assert_eq!(w.a.req("GET", "/v1/code/repos/acme/web", None, t).await.0, StatusCode::OK);
    let names = |list: &Value| list.as_array().unwrap().iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect::<Vec<_>>();
    assert!(names(&w.a.req("GET", "/v1/code/owners/acme/tokens", None, A).await.1).contains(&"agent:rev".to_string()), "named for the bot's handle");
    // Renamed (and its face shuffled): the token is the bot's under its new name.
    let (s, v) = w.a.req("PATCH", "/v1/code/agents/acme/bots/rev", Some(json!({ "handle": "reviewer", "avatar": { "kind": "generated", "seed": "k3x9" } })), A).await;
    assert_eq!((s, v["handle"].as_str(), v["avatar"]["seed"].as_str()), (StatusCode::OK, Some("reviewer"), Some("k3x9")), "{v}");
    assert!(names(&w.a.req("GET", "/v1/code/owners/acme/tokens", None, A).await.1).contains(&"agent:reviewer".to_string()));
    assert_eq!(w.a.req("GET", "/v1/code/repos/acme/web", None, t).await.0, StatusCode::OK);
    // A taken handle and a bad one.
    let (s, v) = w.a.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "reviewer", "provider": "claude", "home": { "kind": "sandbox" } })), A).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::CONFLICT, Some("handle_taken")), "{v}");
    for handle in ["Rev", "-rev", "rev-", "ana", "acme"] {
        let (s, v) = w.a.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": handle, "provider": "claude", "home": { "kind": "sandbox" } })), A).await;
        assert_eq!((s, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_handle")), "{handle}: {v}");
    }
    // Deleted: its tokens go with it.
    assert_eq!(w.a.req("DELETE", "/v1/code/agents/acme/bots/reviewer", None, A).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.a.req("GET", "/v1/code/repos/acme/web", None, t).await.0, StatusCode::UNAUTHORIZED);
    assert!(!names(&w.a.req("GET", "/v1/code/owners/acme/tokens", None, A).await.1).iter().any(|n| n.starts_with("agent:")));
}

/// §5.2: a writer's mention acknowledges in the same request: the answer carries the ack, the
/// bot's tracking comment and its queued turn are there, and its inbox has the wake-up. The same
/// `key` again is the same comment; another mention is another turn of the same session.
#[tokio::test]
async fn a_writers_mention_acks_in_its_own_request() {
    let w = world().await;
    let change = w.change("acme/web").await;
    let path = format!("/v1/code/changes/{change}/comments");
    let body = json!({ "body": "@rev the retry test is flaky, can you look?\n\n```\n@nobody in code\n```", "key": "k1" });
    let (s, c) = w.as_person("ana", "POST", &path, Some(body.clone())).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    assert_eq!(c["author"], json!({ "kind": "person", "user": "ana", "name": "Ana" }));
    assert_eq!((c["acks"][0]["handle"].as_str(), c["acks"].as_array().unwrap().len()), (Some("rev"), 1), "{c}");
    let (_, list) = w.as_person("bo", "GET", &path, None).await;
    let list = list.as_array().unwrap().clone();
    assert_eq!(list.len(), 2, "the comment and the bot's tracking comment: {list:?}");
    assert_eq!((list[1]["tracking"].as_bool(), list[1]["body"].as_str(), list[1]["author"]["handle"].as_str()), (Some(true), Some("Queued."), Some("rev")));
    let sessions = w.sessions(&change).await;
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!((sessions[0]["handle"].as_str(), sessions[0]["display"].as_str(), sessions[0]["turn_count"].as_i64(), sessions[0]["started_by"].as_str()), (Some("rev"), Some("thinking"), Some(1), Some("ana")));
    // The ack names its session and turn, and the subject's sessions come whole, tracking comment and turns.
    let turn = &sessions[0]["turns"][0];
    assert_eq!((c["acks"][0]["session"].clone(), c["acks"][0]["turn"].clone()), (sessions[0]["id"].clone(), turn["id"].clone()), "{c}");
    assert_eq!((sessions[0]["tracking"].clone(), turn["state"].as_str(), turn["origin"].as_str()), (list[1]["id"].clone(), Some("queued"), Some("mention")));
    assert_eq!(w.inbox(), 1);
    let (_, bot) = w.a.req("GET", "/v1/code/agents/acme/bots/rev", None, A).await;
    assert_eq!((bot["busy"].as_i64(), bot["display"].as_str()), (Some(1), Some("thinking")), "{bot}");
    // Its public page counts only what the reader can read: acme/web is private.
    let (_, seen) = w.as_person("bo", "GET", "/v1/code/owners/acme/bots/rev", None).await;
    assert_eq!((seen["id"].clone(), seen["home"]["kind"].as_str(), seen["stats"]["sessions"].as_i64()), (bot["id"].clone(), Some("sandbox"), Some(1)), "{seen}");
    let (_, anon) = w.a.req("GET", "/v1/code/owners/acme/bots/rev", None, None).await;
    assert_eq!((anon["stats"]["sessions"].as_i64(), anon["stats"]["last_at"].clone()), (Some(0), json!(null)), "{anon}");
    let (_, did) = w.as_person("bo", "GET", "/v1/code/owners/acme/bots/rev/activity", None).await;
    assert_eq!((did[0]["kind"].as_str(), did[0]["subject"]["id"].as_str()), (Some("comment"), Some(change.as_str())), "{did}");
    assert_eq!(w.a.req("GET", "/v1/code/owners/acme/bots/rev/activity", None, None).await.1, json!([]));

    // The same key: the same comment, nothing more.
    let (s, again) = w.as_person("ana", "POST", &path, Some(body)).await;
    assert_eq!((s, again["id"].clone()), (StatusCode::OK, c["id"].clone()));
    assert_eq!((w.inbox(), w.sessions(&change).await[0]["turn_count"].as_i64()), (1, Some(1)));
    // Another mention (by the bot's full name): another turn of the same session, no second tracking comment.
    let (s, c2) = w.as_person("ana", "POST", &path, Some(json!({ "body": "@acme/rev also the lint" }))).await;
    assert_eq!((s, c2["acks"][0]["handle"].as_str()), (StatusCode::CREATED, Some("rev")), "{c2}");
    let sessions = w.sessions(&change).await;
    assert_eq!((sessions.len(), sessions[0]["turn_count"].as_i64(), w.inbox()), (1, Some(2), 2));
    assert_eq!(w.as_person("bo", "GET", &path, None).await.1.as_array().unwrap().len(), 3);

    // On an issue too.
    let (_, item) = w.a.req("POST", "/v1/code/repos/acme/web/work", Some(json!({ "title": "flaky" })), A).await;
    let (s, c3) = w.as_person("ana", "POST", &format!("/v1/code/work/{}/comments", item["id"].as_str().unwrap()), Some(json!({ "body": "@rev take this" }))).await;
    assert_eq!((s, c3["subject"]["kind"].as_str(), c3["acks"].as_array().map(Vec::len)), (StatusCode::CREATED, Some("work"), Some(1)), "{c3}");
    // Its author edits it; nobody else does.
    let one = format!("{path}/{}", c2["id"].as_str().unwrap());
    assert_eq!(w.as_person("bo", "PATCH", &one, Some(json!({ "body": "mine now" }))).await.0, StatusCode::FORBIDDEN);
    let (s, e) = w.as_person("ana", "PATCH", &one, Some(json!({ "body": "also the lint, please" }))).await;
    assert_eq!((s, e["body"].as_str(), e["edited_at"].is_i64()), (StatusCode::OK, Some("also the lint, please"), true), "{e}");
}

/// §7.2: a reader's mention, a mention of a bot that can't act in the repo and a mention of
/// nobody start nothing and say nothing: no ack, no session, no inbox row.
#[tokio::test]
async fn a_readers_mention_starts_nothing() {
    let w = world().await;
    let change = w.change("acme/web").await;
    let path = format!("/v1/code/changes/{change}/comments");
    let (s, c) = w.as_person("bo", "POST", &path, Some(json!({ "body": "@rev please fix this" }))).await;
    assert_eq!((s, c["acks"].clone()), (StatusCode::CREATED, json!([])), "a reader comments, and summons nobody: {c}");
    // Ana's notes: rev has no access there.
    let (s, item) = w.as_person("ana", "POST", "/v1/code/repos/ana/notes/work", Some(json!({ "title": "todo" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{item}");
    let (s, c) = w.as_person("ana", "POST", &format!("/v1/code/work/{}/comments", item["id"].as_str().unwrap()), Some(json!({ "body": "@acme/rev @nobody look" }))).await;
    assert_eq!((s, c["acks"].clone()), (StatusCode::CREATED, json!([])), "{c}");
    assert!(w.sessions(&change).await.is_empty());
    assert_eq!(w.inbox(), 0);
    // Comments are a person's or a bot's: not the anonymous public's, nor the admin's.
    assert_eq!(w.as_person("bo", "GET", &path, None).await.1.as_array().unwrap().len(), 1);
    assert_eq!(w.a.req("POST", &path, Some(json!({ "body": "hi" })), None).await.0, StatusCode::NOT_FOUND, "a private repo's change is nobody's to see");
    assert_eq!(w.a.req("POST", &path, Some(json!({ "body": "hi" })), A).await.0, StatusCode::FORBIDDEN);
}

// ── slice 3: turns on a daemon ──

/// How long a wait for a state lasts (each returns as soon as the state is there).
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// acme's machine, a fake daemon with Claude: it records every command, starts a bot's run on
/// `bot.start` (a new thread, or the session's own on a later turn), and ends a run when the
/// test says (`finish`) or when it's interrupted.
struct Home {
    commands: Arc<Mutex<Vec<(String, Command)>>>,
    out: mpsc::UnboundedSender<DaemonFrame>,
    seq: Arc<AtomicU64>,
}

fn entity(v: Value) -> Entity {
    serde_json::from_value(v).unwrap()
}

fn thread_json(id: &str, status: &str, run: Option<&str>, runs: u32) -> Value {
    json!({
        "kind": "thread", "id": id, "project": "prj_web", "title": "rev", "provider": "claude", "model": null,
        "runtime_mode": "auto_edit", "interaction_mode": "default", "cwd": "/src/web", "status": status,
        "active_run": run, "run_count": runs, "pending_requests": 0, "created_at": 1, "updated_at": 1
    })
}

fn run_json(id: &str, thread: &str, ordinal: u32, status: &str) -> Value {
    json!({ "kind": "run", "id": id, "thread": thread, "ordinal": ordinal, "provider": "claude", "model": null, "status": status, "prompt": "p", "requested_at": 1 })
}

fn send(out: &mpsc::UnboundedSender<DaemonFrame>, seq: &AtomicU64, es: Vec<Value>) {
    let items = es.into_iter().map(|e| Stamped { seq: seq.fetch_add(1, Ordering::SeqCst), entity: entity(e) }).collect();
    let _ = out.send(DaemonFrame::Entities { items });
}

impl Home {
    async fn start(w: &World, url: &str) -> Home {
        let (s, v) = w.a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" })), A).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let machine = v["machine"]["id"].as_str().unwrap().to_string();
        let token = v["token"].as_str().unwrap().to_string();
        let mut req = format!("{}/v1/code/agents/connect", url.replace("http://", "ws://")).into_client_request().unwrap();
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let (mut tx, mut rx) = ws.split();
        let mut info = common::daemon::info();
        info.providers = vec![ProviderInfo::new(ProviderId("claude".into()), "Claude".into(), Default::default())];
        let hello = DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info };
        tx.send(Message::text(serde_json::to_string(&hello).unwrap())).await.unwrap();
        let (out, mut outq) = mpsc::unbounded_channel::<DaemonFrame>();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let seq = Arc::new(AtomicU64::new(10));
        let home = Home { commands: commands.clone(), out: out.clone(), seq: seq.clone() };
        send(&out, &seq, vec![json!({ "kind": "project", "id": "prj_web", "name": "web", "path": "/src/web", "repo": { "owner": "acme", "repo": "web" }, "created_at": 1, "updated_at": 1 })]);
        tokio::spawn(async move {
            // Each thread's runs so far.
            let mut runs: BTreeMap<String, u32> = BTreeMap::new();
            loop {
                tokio::select! {
                    f = outq.recv() => match f {
                        Some(f) => if tx.send(Message::text(serde_json::to_string(&f).unwrap())).await.is_err() { return },
                        None => return,
                    },
                    m = rx.next() => {
                        let Some(Ok(Message::Text(t))) = m else {
                            if m.is_none() { return }
                            continue;
                        };
                        let Ok(RelayFrame::Command { id, command, .. }) = serde_json::from_str::<RelayFrame>(t.as_str()) else {
                            let _ = out.send(DaemonFrame::Pong);
                            continue;
                        };
                        commands.lock().unwrap().push((id.clone(), (*command).clone()));
                        let n = commands.lock().unwrap().len();
                        let reply = match &*command {
                            Command::BotStart { thread, .. } => {
                                let t = thread.as_ref().map_or_else(|| format!("thr_bot{n}"), |t| t.0.clone());
                                let ordinal = { let k = runs.entry(t.clone()).or_insert(0); *k += 1; *k };
                                let r = format!("run_{t}_{ordinal}");
                                send(&out, &seq, vec![thread_json(&t, "running", Some(&r), ordinal), run_json(&r, &t, ordinal, "running")]);
                                Reply::Created { id: t }
                            }
                            Command::RunInterrupt { thread } => {
                                let k = runs.get(&thread.0).copied().unwrap_or(1);
                                let r = format!("run_{}_{k}", thread.0);
                                send(&out, &seq, vec![run_json(&r, &thread.0, k, "interrupted"), thread_json(&thread.0, "idle", None, k)]);
                                Reply::Ok
                            }
                            _ => Reply::Ok,
                        };
                        let _ = out.send(DaemonFrame::Reply { id, result: reply });
                    }
                }
            }
        });
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let (_, v) = w.a.req("GET", "/v1/code/agents/acme/machines", None, A).await;
            if v.as_array().unwrap().iter().any(|m| m["id"] == machine.as_str() && m["online"] == true) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the home never came online");
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let (s, v) = w.a.req("PATCH", "/v1/code/agents/acme/bots/rev", Some(json!({ "home": { "kind": "machine", "id": machine } })), A).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        home
    }

    fn sent(&self, kind: &str) -> Vec<(String, Command)> {
        self.commands.lock().unwrap().iter().filter(|(_, c)| serde_json::to_value(c).unwrap()["type"] == kind).cloned().collect()
    }

    /// The `n`th command of `kind` (1-based), once it's come.
    async fn nth(&self, kind: &str, n: usize) -> (String, Command) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            if let Some(c) = self.sent(kind).get(n - 1) {
                return c.clone();
            }
            assert!(tokio::time::Instant::now() < deadline, "no {kind} #{n} came: {:?}", self.commands.lock().unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// A step of the run (a node), as the mirror shows it.
    fn node(&self, thread: &str, ordinal: u32, n: u32, body: Value) {
        let r = format!("run_{thread}_{ordinal}");
        send(&self.out, &self.seq, vec![json!({ "kind": "node", "id": format!("nod_{thread}_{ordinal}_{n}"), "thread": thread, "run": r, "ordinal": n, "status": "running", "started_at": 1000, "body": body })]);
    }

    /// The run ends.
    fn finish(&self, thread: &str, ordinal: u32, status: &str) {
        let r = format!("run_{thread}_{ordinal}");
        send(&self.out, &self.seq, vec![run_json(&r, thread, ordinal, status), thread_json(thread, "idle", None, ordinal)]);
    }
}

/// A bot's start, taken apart: (command id, thread asked to go on, prompt, branch, its token).
fn started(c: &(String, Command)) -> (String, Option<String>, String, String, String) {
    let Command::BotStart { thread, prompt, branch, mcp, isolated, project, .. } = &c.1 else { panic!("not a bot.start: {:?}", c.1) };
    assert!(isolated, "a bot's CLI starts without the checkout's config (§7.1)");
    assert_eq!((project.0.as_str(), mcp.name.as_str()), ("prj_web", "roll"));
    assert!(mcp.url.ends_with("/v1/code/mcp"), "{}", mcp.url);
    let token = mcp.headers["Authorization"].strip_prefix("Bearer ").unwrap().to_string();
    (c.0.clone(), thread.as_ref().map(|t| t.0.clone()), prompt.clone(), branch.clone(), token)
}

impl World {
    /// The session `id`, as the admin reads it, once `f` holds.
    async fn session_until(&self, id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let (_, v) = self.a.req("GET", &format!("/v1/code/agents/acme/bots/rev/sessions/{id}"), None, A).await;
            if f(&v) {
                return v;
            }
            assert!(tokio::time::Instant::now() < deadline, "{what}: {v}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// The bot's tracking comment on a change, once it says something starting with `prefix`.
    async fn tracking_until(&self, change: &str, prefix: &str) -> Value {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let (_, list) = self.as_person("ana", "GET", &format!("/v1/code/changes/{change}/comments"), None).await;
            let t = list.as_array().unwrap().iter().find(|c| c["tracking"] == true).cloned().unwrap_or_default();
            if t["body"].as_str().is_some_and(|b| b.starts_with(prefix)) {
                return t;
            }
            assert!(tokio::time::Instant::now() < deadline, "the tracking comment never said {prefix:?}: {list}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn report(&self, session: &str, token: &str, body: Value) -> StatusCode {
        self.a.req("POST", &format!("/v1/code/agents/acme/bots/rev/sessions/{session}/report"), Some(body), Some(token)).await.0
    }
}

/// §5.2, §7.6: a writer's mention runs a turn on the bot's home: `bot.start` with the labelled,
/// fenced prompt, the bot's own branch, roll's MCP server and the turn's token; the tracking
/// comment and `live` follow the mirror; the same person's next message steers the turn, another
/// writer's is a turn of its own that goes on in the session's thread after it; the bot's report,
/// with its own token only, ends the turn with its answer when the run does.
#[tokio::test]
async fn a_mention_runs_a_turn_on_the_fake_provider_and_reports() {
    let w = world().await;
    w.a.code.automations.set_tick(std::time::Duration::from_millis(50));
    let url = w.a.serve().await;
    let home = Home::start(&w, &url).await;
    let change = w.change("acme/web").await;
    let path = format!("/v1/code/changes/{change}/comments");
    let (s, c) = w.as_person("ana", "POST", &path, Some(json!({ "body": "@rev the retry test is flaky, can you look?" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let (session, turn) = (c["acks"][0]["session"].as_str().unwrap().to_string(), c["acks"][0]["turn"].as_str().unwrap().to_string());
    let (id, thread, prompt, branch, token) = started(&home.nth("bot.start", 1).await);
    assert_eq!((id, thread), (format!("bot_{turn}"), None));
    assert!(branch.starts_with("bot/rev/"), "{branch}");
    assert!(prompt.contains("## What @ana asks (they may summon you)\n\n@rev the retry test is flaky"), "{prompt}");
    assert!(prompt.contains("<untrusted from=\"@") && prompt.contains("kind=\"change_description\""), "the change's description is fenced: {prompt}");
    assert!(prompt.contains(&format!("session \\\"{session}\\\"")) || prompt.contains(&format!("session \"{session}\"")), "{prompt}");
    let thread = "thr_bot1";
    w.tracking_until(&change, "Thinking…").await;
    // The mirror's step is the session's live state.
    home.node(thread, 1, 1, json!({ "type": "tool", "name": "Bash", "kind": "command", "title": "cargo test retry", "output": "running 3 tests\n" }));
    let v = w.session_until(&session, "working on cargo test", |v| v["live"]["step"]["arg"] == "cargo test retry" && v["display"] == "working").await;
    let step = &v["live"]["step"];
    assert_eq!((v["turns"][0]["state"].as_str(), step["kind"].as_str(), step["status"].as_str()), (Some("running"), Some("test"), Some("running")), "{v}");
    assert_eq!((step["output"].as_str(), v["log"]["steps"][0]["arg"].as_str()), (Some("running 3 tests\n"), Some("cargo test retry")), "a member reads the output and the log: {v}");
    w.tracking_until(&change, "Working: cargo test retry").await;
    // Ana again: a steer on the next step. Bo (a writer now): a turn of its own, after this one.
    let (_, c2) = w.as_person("ana", "POST", &path, Some(json!({ "body": "@rev also check the lint" }))).await;
    assert_eq!(c2["acks"][0]["turn"].as_str(), Some(turn.as_str()), "{c2}");
    let (steer_id, steer) = home.nth("message.send", 1).await;
    assert_eq!(steer_id, format!("bot_{turn}_steer_0"));
    assert!(matches!(steer, Command::MessageSend { ref text, mode: agent_proto::SendMode::Steer, .. } if text == "@rev also check the lint"), "{steer:?}");
    w.set("bo", RepoPermission::Write);
    let (_, c3) = w.as_person("bo", "POST", &path, Some(json!({ "body": "@rev and the docs" }))).await;
    assert_ne!(c3["acks"][0]["turn"].as_str(), Some(turn.as_str()), "{c3}");
    // Only the turn's own token reports.
    let report = json!({ "status": "done", "summary": "Fixed the flaky retry test.", "changed": { "branch": branch, "commits": 1, "pushed": true }, "left": [] });
    let bos = w.token("acme", "me").await;
    assert_eq!(w.report(&session, &bos, report.clone()).await, StatusCode::FORBIDDEN);
    assert_eq!(w.report(&session, &token, report).await, StatusCode::NO_CONTENT);
    home.finish(thread, 1, "completed");
    w.tracking_until(&change, "Done in").await;
    let v = w.session_until(&session, "the first turn done", |v| v["turns"][0]["state"] == "done").await;
    assert_eq!((v["turns"][0]["report"]["summary"].as_str(), v["turns"][0]["reply"].as_str()), (Some("Fixed the flaky retry test."), Some("Fixed the flaky retry test.")), "{v}");
    assert_eq!((v["live"].clone(), v["log"]["turn"].as_str(), v["log"]["steps"][0]["kind"].as_str()), (Value::Null, Some(turn.as_str()), Some("test")), "the work log stays: {v}");
    assert_eq!((v["turns"][0]["steers"][0]["text"].as_str(), v["turns"][0]["steers"][0]["by"].as_str()), (Some("@rev also check the lint"), Some("ana")), "{v}");
    let (_, list) = w.as_person("ana", "GET", &path, None).await;
    assert!(list.as_array().unwrap().iter().any(|c| c["author"]["handle"] == "rev" && c["tracking"] == false && c["body"] == "Fixed the flaky retry test."), "the answer: {list}");
    // Its token stops working once the grace after its turn's end is over.
    let expires: i64 = w.a.code.db.sql().query_row("SELECT MAX(expires_at) FROM owner_tokens WHERE turn_id = ?", [turn.as_str()], |r| r.get(0)).unwrap();
    assert!(expires <= code_control::db::now() + code_control::bots::TURN_TOKEN_GRACE_S, "{expires}");
    // Bo's turn goes on in the session's thread, with a token of its own.
    let (_, thread2, prompt2, branch2, token2) = started(&home.nth("bot.start", 2).await);
    assert_eq!((thread2.as_deref(), branch2.as_str()), (Some(thread), branch.as_str()));
    assert!(prompt2.contains("## What @bo asks") && token2 != token, "{prompt2}");
    assert_eq!(w.report(&session, &token, json!({ "status": "done", "summary": "x" })).await, StatusCode::CONFLICT, "the first turn's token isn't this turn's");
    assert_eq!(w.report(&session, &token2, json!({ "status": "done", "summary": "Docs updated." })).await, StatusCode::NO_CONTENT);
    home.finish(thread, 2, "completed");
    let v = w.session_until(&session, "the second turn done", |v| v["turns"][1]["state"] == "done").await;
    assert_eq!((v["open"].as_bool(), v["display"].as_str(), v["live"].clone()), (Some(true), Some("done"), Value::Null), "{v}");
}

/// §5.9: a writer's `@rev stop` stops the session: the running turn is interrupted on the home
/// (once, by its own command id), it's `stopped` when the mirror shows that, and its tracking
/// comment says who stopped it and what was kept. The session takes no more messages.
#[tokio::test]
async fn stop_interrupts_and_says_what_was_kept() {
    let w = world().await;
    w.a.code.automations.set_tick(std::time::Duration::from_millis(50));
    let url = w.a.serve().await;
    let home = Home::start(&w, &url).await;
    let change = w.change("acme/web").await;
    let path = format!("/v1/code/changes/{change}/comments");
    let (_, c) = w.as_person("ana", "POST", &path, Some(json!({ "body": "@rev rewrite the retry loop" }))).await;
    let (session, turn) = (c["acks"][0]["session"].as_str().unwrap().to_string(), c["acks"][0]["turn"].as_str().unwrap().to_string());
    home.nth("bot.start", 1).await;
    w.tracking_until(&change, "Thinking…").await;
    let (s, stop) = w.as_person("ana", "POST", &path, Some(json!({ "body": "@rev stop" }))).await;
    assert_eq!((s, stop["acks"].clone()), (StatusCode::CREATED, json!([])), "a stop starts no turn: {stop}");
    let (id, cmd) = home.nth("run.interrupt", 1).await;
    assert_eq!((id, matches!(cmd, Command::RunInterrupt { ref thread } if thread.0 == "thr_bot1")), (format!("bot_stop_{turn}"), true));
    let t = w.tracking_until(&change, "Stopped by @ana at").await;
    assert!(t["body"].as_str().unwrap().ends_with("Nothing was pushed."), "{t}");
    let v = w.session_until(&session, "stopped", |v| v["turns"][0]["state"] == "stopped").await;
    assert_eq!((v["open"].as_bool(), v["ended"].as_str(), v["display"].as_str()), (Some(false), Some("stopped"), Some("done")), "{v}");
    let changed = &v["turns"][0]["report"]["changed"];
    assert_eq!((changed["pushed"].as_bool(), changed["commits"].as_u64()), (Some(false), Some(0)), "what it kept: {v}");
    assert!(changed["branch"].as_str().is_some_and(|b| b.starts_with("bot/rev/")), "{v}");
    let (s, e) = w.as_person("ana", "POST", &format!("/v1/code/agents/acme/bots/rev/sessions/{session}/messages"), Some(json!({ "message": "go on", "key": "k" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("session_closed")), "{e}");
    assert_eq!(home.sent("run.interrupt").len(), 1, "interrupted once");
}

/// §7.6: a run that ends without the bot's report fails, saying what its last step was. Here
/// it's a chat (`POST …/sessions`), which runs the same way as a mention.
#[tokio::test]
async fn a_run_without_its_report_fails_visibly() {
    let w = world().await;
    w.a.code.automations.set_tick(std::time::Duration::from_millis(50));
    let url = w.a.serve().await;
    let home = Home::start(&w, &url).await;
    let body = json!({ "subject": { "kind": "chat" }, "message": "what does the retry loop do?", "key": "q1" });
    let (s, v) = w.as_person("ana", "POST", "/v1/code/agents/acme/bots/rev/sessions", Some(body.clone())).await;
    assert_eq!((s, v["subject"]["kind"].as_str(), v["turns"][0]["origin"].as_str()), (StatusCode::CREATED, Some("chat"), Some("chat")), "{v}");
    let session = v["id"].as_str().unwrap().to_string();
    let (s, again) = w.as_person("ana", "POST", "/v1/code/agents/acme/bots/rev/sessions", Some(body)).await;
    assert_eq!((s, again["id"].as_str()), (StatusCode::OK, Some(session.as_str())), "the same key, the same session");
    let (_, _, prompt, _, _) = started(&home.nth("bot.start", 1).await);
    assert!(prompt.contains("what does the retry loop do?"), "{prompt}");
    home.node("thr_bot1", 1, 1, json!({ "type": "message", "text": "I looked around the retry loop." }));
    home.finish("thr_bot1", 1, "completed");
    let v = w.session_until(&session, "failed", |v| v["turns"][0]["state"] == "failed").await;
    assert_eq!(
        (v["turns"][0]["reason"].as_str(), v["turns"][0]["reason_text"].as_str(), v["display"].as_str()),
        (Some("no_report"), Some("Failed: @rev stopped without saying what it did. Its last step was: I looked around the retry loop."), Some("failed")),
        "{v}"
    );
}
