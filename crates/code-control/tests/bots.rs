//! roll bots, slices 1 and 2 (docs/code/bots.md §13): bots as records, the bot caller's rights,
//! comments, and what a mention does.

mod common;

use axum::http::StatusCode;
use code_control::{OrgAccess, OrgPeople, OrgPerson, OrgReach, Orgs, RepoPermission};
use common::{App, app};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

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
    // Renamed: the token is the bot's under its new name.
    let (s, v) = w.a.req("PATCH", "/v1/code/agents/acme/bots/rev", Some(json!({ "handle": "reviewer" })), A).await;
    assert_eq!((s, v["handle"].as_str()), (StatusCode::OK, Some("reviewer")), "{v}");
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
