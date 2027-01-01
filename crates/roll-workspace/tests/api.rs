//! `/v1/workspace` in process, on SQLite in a tempdir (docs/workspace.md).

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Api {
    router: Router,
    ws: Arc<roll_workspace::Workspace>,
    _dir: tempfile::TempDir,
}

/// People as roll accounts has them: `usr_<handle>` with `<handle>@example.com`.
struct People;

impl roll_workspace::People for People {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        let handle = user.strip_prefix("usr_")?;
        (handle != "gone").then(|| roll_workspace::Person { handle: handle.into(), email: Some(format!("{handle}@example.com")), admin: handle == "root" })
    }

    fn user_by_handle(&self, handle: &str) -> Option<String> {
        (handle != "gone").then(|| format!("usr_{handle}"))
    }
}

/// As [`People`], with bob's account disabled while it says so.
#[derive(Default)]
struct BobDisabled(std::sync::atomic::AtomicBool);

impl roll_workspace::People for BobDisabled {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        People.person(user).filter(|_| user != "usr_bob" || !self.0.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn user_by_handle(&self, handle: &str) -> Option<String> {
        People.user_by_handle(handle)
    }

    fn address(&self, user: &str) -> Result<Option<String>, String> {
        People.address(user)
    }
}

/// As [`People`], with bob's account at another address while it says so.
#[derive(Default)]
struct BobMoves(std::sync::atomic::AtomicBool);

impl roll_workspace::People for BobMoves {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        let mut p = People.person(user)?;
        if user == "usr_bob" && self.0.load(std::sync::atomic::Ordering::SeqCst) {
            p.email = Some("bob@second.example".into());
        }
        Some(p)
    }
}

impl Api {
    fn new() -> Api {
        Api::with(Arc::new(People))
    }

    fn with(people: Arc<dyn roll_workspace::People>) -> Api {
        let dir = tempfile::tempdir().unwrap();
        let target = code_sql::Target::Sqlite(dir.path().join("workspace.db"));
        let db = code_sql::Db::open_or_test(&target, "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(db).unwrap());
        ws.set_people(people);
        ws.set_web_url("https://roll.example");
        // The sequencer, as rolld runs it on the lease's holder (a node on its own holds it).
        ws.run_feed_jobs(Arc::new(|| true));
        Api { router: roll_workspace::router(ws.clone()), ws, _dir: dir }
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(None, method, path, body).await
    }

    /// As a signed-in user (`usr_…`), as rolld's gate would mark the request; `None`: the
    /// operator.
    async fn call_as(&self, user: Option<&str>, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = Request::builder().method(method).uri(path).header("content-type", "application/json");
        let mut req = req.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        if let Some(u) = user {
            let signed_in = roll_auth::SignedIn { user: u.into(), handle: u.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_test".into() };
            req.extensions_mut().insert(signed_in);
            // What rolld's gate adds: the person's memberships as their session's grant, now.
            let scope = roll_auth::roles::session_scope(&self.ws.memberships_of(u).unwrap());
            req.extensions_mut().insert(roll_auth::Grant { id: "ses_test".into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(scope), user: Some(u.into()), ask_otherwise: false, consented: false });
        }
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() })
    }

    /// `req` as `user` would send it through rolld's gate (`None`: the operator).
    fn signed(&self, user: Option<&str>, mut req: Request<Body>) -> Request<Body> {
        if let Some(u) = user {
            let signed_in = roll_auth::SignedIn { user: u.into(), handle: u.into(), admin: false, code_owner: None, fresh_until: 0, session: format!("ses_{u}") };
            req.extensions_mut().insert(signed_in);
            let scope = roll_auth::roles::session_scope(&self.ws.memberships_of(u).unwrap());
            req.extensions_mut().insert(roll_auth::Grant { id: "ses_test".into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(scope), user: Some(u.into()), ask_otherwise: false, consented: false });
        }
        req
    }

    /// The live feed as a stream (`Accept: text/event-stream`), from `last` (`Last-Event-ID`).
    async fn live(&self, user: Option<&str>, last: Option<&str>) -> Live {
        let mut req = Request::builder().method(Method::GET).uri("/v1/workspace/feed").header("accept", "text/event-stream");
        if let Some(l) = last {
            req = req.header("last-event-id", l);
        }
        let resp = self.router.clone().oneshot(self.signed(user, req.body(Body::empty()).unwrap())).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["cache-control"], "private, no-cache");
        Live { body: resp.into_body(), buf: String::new() }
    }

    /// A page of the live feed after `after` (what's written so far stamped first).
    async fn feed(&self, user: Option<&str>, after: &str) -> (StatusCode, Value) {
        self.ws.sequence().unwrap();
        self.call_as(user, Method::GET, &format!("/v1/workspace/feed?after={after}"), None).await
    }

    /// The live feed's head as `user`'s cursor.
    async fn head(&self, user: Option<&str>) -> String {
        self.ws.sequence().unwrap();
        self.call_as(user, Method::GET, "/v1/workspace/feed?latest=1", None).await.1["next"].as_str().unwrap().to_string()
    }

    async fn create(&self, name: &str) -> Value {
        let (s, p) = self.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await;
        assert_eq!(s, StatusCode::CREATED, "{p}");
        p
    }
}

/// An open live feed stream: its events as they arrive.
struct Live {
    body: Body,
    buf: String,
}

impl Live {
    /// The next event (its `event:` name, its `id:` and its JSON), within ten seconds.
    async fn next(&mut self) -> (String, String, Value) {
        self.try_next().await.expect("the stream is open")
    }

    async fn try_next(&mut self) -> Option<(String, String, Value)> {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..end + 2).collect();
                let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name)).map(str::trim).map(str::to_string);
                if let (Some(id), Some(data)) = (field("id:"), field("data:")) {
                    return Some((field("event:").unwrap_or_else(|| "message".into()), id, serde_json::from_str(&data).unwrap()));
                }
                continue;
            }
            let frame = tokio::time::timeout(std::time::Duration::from_secs(10), self.body.frame()).await.expect("an event within 10 s")?.unwrap();
            if let Ok(data) = frame.into_data() {
                self.buf.push_str(std::str::from_utf8(&data).unwrap());
            }
        }
    }

    /// Events until one of `kind` arrives: their kinds, and that one.
    async fn until(&mut self, kind: &str) -> (Vec<String>, Value) {
        let mut seen = Vec::new();
        loop {
            let (_, _, e) = self.next().await;
            seen.push(e["kind"].as_str().unwrap_or("").to_string());
            if e["kind"] == kind {
                return (seen, e);
            }
        }
    }
}

fn kinds(page: &Value) -> Vec<String> {
    page["events"].as_array().unwrap().iter().map(|e| format!("{} {}", e["kind"].as_str().unwrap(), e["data"]["ref"].as_str().or(e["data"]["user"].as_str()).unwrap_or("-"))).collect()
}

/// The live feed (docs/workspace.md, "The live feed"): a stream sends each change as it's stamped;
/// one that drops and comes back with its last id gets what it missed, in order, and nothing twice.
/// Cursors are opaque.
#[tokio::test]
async fn the_live_feed_resumes_from_its_cursor_after_a_disconnect() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let put = |kind: &str, r: &str| format!("/v1/workspace/projects/{id}/resources/{kind}/{r}");

    // From now (what's stamped so far): what's placed after it opens arrives as it's stamped.
    api.ws.sequence().unwrap();
    let mut live = api.live(Some("usr_ada"), None).await;
    let (s, _) = api.call_as(Some("usr_ada"), Method::PUT, &put("bucket", "assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, last, e) = live.next().await;
    assert_eq!((e["kind"].as_str(), e["project"].as_str(), e["data"]["ref"].as_str(), e["cursor"].as_str()), (Some("resource.placed"), Some(id.as_str()), Some("assets"), Some(last.as_str())), "{e}");
    assert!(last.starts_with("w1") && e.get("seq").is_none(), "opaque: {last}");
    drop(live);

    // While it's away: a cache is made and the bucket taken off.
    api.call_as(Some("usr_ada"), Method::PUT, &put("redis", "rds_cache"), Some(json!({ "x": 300, "y": 0 }))).await;
    api.call_as(Some("usr_ada"), Method::DELETE, &put("bucket", "assets"), None).await;
    let mut live = api.live(Some("usr_ada"), Some(&last)).await;
    let (_, _, first) = live.next().await;
    let (_, b, second) = live.next().await;
    assert_eq!((first["kind"].as_str(), first["data"]["ref"].as_str()), (Some("resource.placed"), Some("rds_cache")));
    assert_eq!((second["kind"].as_str(), second["data"]["ref"].as_str(), second["data"]["reason"].as_str()), (Some("resource.removed"), Some("assets"), Some("removed")));
    // The same from a page, after the same cursor.
    let (_, page) = api.feed(Some("usr_ada"), &last).await;
    assert_eq!((kinds(&page), &page["next"]), (vec!["resource.placed rds_cache".to_string(), "resource.removed assets".to_string()], &json!(b)));
}

/// The stream asks again what its caller reaches as it reads: someone added to a project while
/// their stream is open gets that project's events from then on, never skipped for good.
#[tokio::test]
async fn a_person_added_while_streaming_gets_the_projects_events() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    // Bob's tab is open before he's in the project, and following the node's reader.
    api.ws.sequence().unwrap();
    let mut live = api.live(Some("usr_bob"), None).await;
    let reader = tokio::spawn(async move { live.until("resource.placed").await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "bob@example.com", "role": "developer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    api.call_as(Some("usr_ada"), Method::PUT, &at("/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (seen, placed) = reader.await.unwrap();
    assert!(seen.contains(&"member.added".to_string()), "{seen:?}");
    assert_eq!(placed["data"]["ref"], "assets");
    // The same for a tab that opens before and reads only afterwards (its catch-up).
    let start = api.head(Some("usr_carol")).await;
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "carol@example.com", "role": "viewer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_carol"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    api.call_as(Some("usr_ada"), Method::PUT, &at("/resources/redis/rds_cache"), Some(json!({ "x": 300, "y": 0 }))).await;
    api.ws.sequence().unwrap();
    let mut late = api.live(Some("usr_carol"), Some(&start)).await;
    let (seen, _) = late.until("resource.placed").await;
    assert!(seen.contains(&"member.added".to_string()), "{seen:?}");
}

/// Whether a stream's session still works is asked again before it hands anything over: one
/// signed out gets a `reset` (`credential`) and the stream ends.
#[tokio::test]
async fn a_stream_ends_once_its_session_does() {
    struct Sessions(Arc<std::sync::atomic::AtomicBool>);
    impl roll_workspace::Sessions for Sessions {
        fn session_live(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(self.0.load(std::sync::atomic::Ordering::SeqCst))
        }
        fn is_admin(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
    }
    let api = Api::new();
    let live_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    api.ws.set_sessions(Arc::new(Sessions(live_flag.clone())));
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let mut live = api.live(Some("usr_ada"), None).await;
    live_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    api.call_as(Some("usr_ada"), Method::PUT, &format!("/v1/workspace/projects/{id}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (event, _, data) = live.next().await;
    assert_eq!((event.as_str(), &data["code"]), ("reset", &json!("credential")), "{data}");
    assert!(live.try_next().await.is_none(), "the stream ends");
}

/// An admin's session reads as the operator: one that stops being an admin's gets `reset`
/// (`credential`) and the stream ends, so the reconnect is decided as what it is now.
#[tokio::test]
async fn a_stream_ends_once_its_admin_is_demoted() {
    struct Sessions(Arc<std::sync::atomic::AtomicBool>);
    impl roll_workspace::Sessions for Sessions {
        fn session_live(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn is_admin(&self, _: &str) -> Result<bool, String> {
            Ok(self.0.load(std::sync::atomic::Ordering::SeqCst))
        }
    }
    let api = Api::new();
    let admin = Arc::new(std::sync::atomic::AtomicBool::new(true));
    api.ws.set_sessions(Arc::new(Sessions(admin.clone())));
    let id = api.create("shop").await["id"].as_str().unwrap().to_string();
    api.ws.sequence().unwrap();
    let mut req = Request::builder().method(Method::GET).uri("/v1/workspace/feed").header("accept", "text/event-stream").body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_root".into(), handle: "root".into(), admin: true, code_owner: None, fresh_until: 0, session: "ses_root".into() });
    let resp = api.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut live = Live { body: resp.into_body(), buf: String::new() };
    // Every tenant's while an admin.
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(live.next().await.2["kind"], "resource.placed");
    admin.store(false, std::sync::atomic::Ordering::SeqCst);
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/redis/rds_cache"), Some(json!({ "x": 300, "y": 0 }))).await;
    let (event, _, data) = live.next().await;
    assert_eq!((event.as_str(), &data["code"]), ("reset", &json!("credential")), "{data}");
    assert!(live.try_next().await.is_none(), "the stream ends");
}

/// roll-access's answer about a token, as the test sets it: its rules, or revoked.
struct TokenGrants(std::sync::Mutex<Option<roll_auth::scope::Scope>>);

impl roll_auth::Grants for TokenGrants {
    fn grant(&self, id: &str) -> Option<roll_auth::Grant> {
        let scope = self.0.lock().unwrap().clone()?;
        Some(roll_auth::Grant { id: id.into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false })
    }
}

/// A token's rules are read again before anything is handed over: one narrowed to a project stops
/// getting the other's at once, and one revoked gets `reset` (`credential`).
#[tokio::test]
async fn a_tokens_stream_follows_its_rules_as_they_are_now() {
    use roll_auth::roles::{Membership, Role};
    let api = Api::new();
    let a = api.create("shop").await["id"].as_str().unwrap().to_string();
    let b = api.create("blog").await["id"].as_str().unwrap().to_string();
    let rules = |ps: &[&str]| roll_auth::roles::session_scope(&ps.iter().map(|p| Membership { project: p.to_string(), role: Role::Viewer, environments: None }).collect::<Vec<_>>());
    let grants = Arc::new(TokenGrants(std::sync::Mutex::new(Some(rules(&[&a, &b])))));
    api.ws.set_grants(grants.clone());
    api.ws.sequence().unwrap();
    let mut req = Request::builder().method(Method::GET).uri("/v1/workspace/feed").header("accept", "text/event-stream").body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::Grant { id: "tok_ci".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules(&[&a, &b])), user: None, ask_otherwise: false, consented: false });
    let resp = api.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut live = Live { body: resp.into_body(), buf: String::new() };

    // Narrowed to the shop while the stream is open: the blog's placement isn't handed over.
    *grants.0.lock().unwrap() = Some(rules(&[&a]));
    api.call(Method::PUT, &format!("/v1/workspace/projects/{b}/resources/bucket/drafts"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.call(Method::PUT, &format!("/v1/workspace/projects/{a}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (_, _, e) = live.next().await;
    assert_eq!((e["project"].as_str(), e["data"]["ref"].as_str()), (Some(a.as_str()), Some("assets")), "{e}");

    // Revoked: the next thing it would get ends it.
    *grants.0.lock().unwrap() = None;
    api.call(Method::PUT, &format!("/v1/workspace/projects/{a}/resources/redis/rds_cache"), Some(json!({ "x": 300, "y": 0 }))).await;
    let (event, _, data) = live.next().await;
    assert_eq!((event.as_str(), &data["code"]), ("reset", &json!("credential")), "{data}");
    assert!(live.try_next().await.is_none(), "the stream ends");
}

/// One session or token holds at most eight streams on a node; another credential still gets its
/// own.
#[tokio::test]
async fn a_credential_holds_at_most_eight_streams() {
    let api = Api::new();
    let open = |user: &'static str| {
        let req = Request::builder().method(Method::GET).uri("/v1/workspace/feed").header("accept", "text/event-stream").body(Body::empty()).unwrap();
        api.router.clone().oneshot(api.signed(Some(user), req))
    };
    let mut held = Vec::new();
    for _ in 0..8 {
        let resp = open("usr_ada").await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        held.push(resp);
    }
    let resp = open("usr_ada").await.unwrap();
    let status = resp.status();
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!((status, &body["code"]), (StatusCode::TOO_MANY_REQUESTS, &json!("limit")));
    assert_eq!(open("usr_bob").await.unwrap().status(), StatusCode::OK, "another session's own");
    // One closed frees its place.
    drop(held.pop());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(open("usr_ada").await.unwrap().status(), StatusCode::OK);
}

/// Taken out of a project while streaming: the stream hands over that removal, then nothing more
/// of the project.
#[tokio::test]
async fn a_streaming_member_taken_out_hears_it_then_nothing_more() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "bob@example.com", "role": "developer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    let (_, own) = api.call_as(Some("usr_bob"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "mine" }))).await;
    let own = own["id"].as_str().unwrap().to_string();
    api.ws.sequence().unwrap();
    let mut live = api.live(Some("usr_bob"), None).await;
    let reader = tokio::spawn(async move { live.until("resource.placed").await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(api.call_as(Some("usr_ada"), Method::DELETE, &at("/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    api.call_as(Some("usr_ada"), Method::PUT, &at("/resources/bucket/secret-plans"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.call_as(Some("usr_bob"), Method::PUT, &format!("/v1/workspace/projects/{own}/resources/bucket/notes"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (seen, placed) = reader.await.unwrap();
    assert!(seen.contains(&"member.removed".to_string()), "{seen:?}");
    assert_eq!((placed["project"].as_str(), placed["data"]["ref"].as_str()), (Some(own.as_str()), Some("notes")), "never the project they left: {seen:?}");
}

/// A deleted org project's `project.deleted` reaches the org's people who reached it, never a
/// member while the org's base role for projects was `none`.
#[tokio::test]
async fn an_org_projects_deletion_reaches_only_who_reached_it() {
    let api = Api::new();
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "bob", "role": "member" }))).await;
    api.call_as(bob, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    let make = |name: &'static str| {
        let api = &api;
        async move { api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": name, "org": "acme" }))).await.1["id"].as_str().unwrap().to_string() }
    };
    let (web, ops) = (make("web").await, make("ops").await);
    // Bob reaches the org's projects (its base role), then a deletion reaches him.
    let start = api.head(bob).await;
    assert_eq!(api.call_as(ann, Method::DELETE, &format!("/v1/workspace/projects/{web}"), None).await.0, StatusCode::NO_CONTENT);
    let (_, page) = api.feed(bob, &start).await;
    assert_eq!(kinds(&page), vec!["project.deleted -"], "{page}");
    // A base of `none`: he never reached ops, and its deletion says nothing to him.
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "base_project_role": "none" }))).await;
    let start = api.head(bob).await;
    assert_eq!(api.call_as(ann, Method::DELETE, &format!("/v1/workspace/projects/{ops}"), None).await.0, StatusCode::NO_CONTENT);
    let (_, page) = api.feed(bob, &start).await;
    assert_eq!(kinds(&page), Vec::<String>::new(), "{page}");
    assert!(!page.to_string().contains("ops"), "{page}");
}

/// Each event is for whoever reaches its project when it's read: someone taken out hears that
/// they were, then nothing more of it; someone outside never hears anything; a move between
/// projects names neither side to the other.
#[tokio::test]
async fn someone_who_loses_a_project_stops_getting_its_events() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "bob@example.com", "role": "developer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    let (bob, eve) = (api.head(Some("usr_bob")).await, api.head(Some("usr_eve")).await);

    api.call_as(Some("usr_ada"), Method::PUT, &at("/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (_, page) = api.feed(Some("usr_bob"), &bob).await;
    assert_eq!(kinds(&page), vec!["resource.placed assets"]);
    let bob = page["next"].as_str().unwrap().to_string();

    assert_eq!(api.call_as(Some("usr_ada"), Method::DELETE, &at("/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    api.call_as(Some("usr_ada"), Method::PUT, &at("/resources/redis/rds_cache"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (_, page) = api.feed(Some("usr_bob"), &bob).await;
    assert_eq!(kinds(&page), vec!["member.removed usr_bob"], "{page}");
    assert_ne!(page["next"].as_str(), Some(bob.as_str()), "the cursor passes what they don't see");

    let (_, page) = api.feed(Some("usr_eve"), &eve).await;
    assert_eq!(kinds(&page), Vec::<String>::new());
    // Ada sees all of it, the invite's address too (she manages the project).
    let all = api.call_as(Some("usr_ada"), Method::GET, "/v1/workspace/feed", None).await.1;
    assert!(all.to_string().contains("bob@example.com"), "{all}");

    // Moved to another of hers: the old canvas hears it went, without the new one's id.
    let (_, other) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "other" }))).await;
    let from = api.head(Some("usr_ada")).await;
    api.call_as(Some("usr_ada"), Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", other["id"].as_str().unwrap()), Some(json!({ "x": 0, "y": 0 }))).await;
    let (_, page) = api.feed(Some("usr_ada"), &from).await;
    assert!(!page.to_string().contains(&format!("\"to\":\"{}", other["id"].as_str().unwrap())) && !page.to_string().contains(&format!("\"from\":\"{id}")), "{page}");
}

/// Events of the high-volume kinds older than the kept window go, and a cursor from before what's
/// kept (or one this feed never made) is told to start again from the head: a page's 410
/// `resync`, a stream's `reset`.
#[tokio::test]
async fn a_cursor_from_before_whats_kept_is_told_to_resync() {
    let api = Api::new();
    let id = api.create("shop").await["id"].as_str().unwrap().to_string();
    let old = api.head(None).await;
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ws.sequence().unwrap();
    let later = code_sql::now_ms() + (roll_workspace::feed::KEEP_DAYS + 1) * 86_400_000;
    assert_eq!(api.ws.prune(later).unwrap(), 1, "the placement goes; the project's making and its members' stay");
    let head = api.head(None).await;
    let (s, page) = api.feed(None, &old).await;
    assert_eq!((s, &page["code"], &page["next"]), (StatusCode::GONE, &json!("resync"), &json!(head)), "{page}");
    let (s, page) = api.feed(None, "w1nothex").await;
    assert_eq!((s, &page["code"]), (StatusCode::GONE, &json!("resync")));

    let mut live = api.live(None, Some(&old)).await;
    let (event, id_now, data) = live.next().await;
    assert_eq!((event.as_str(), id_now.as_str(), &data["code"]), ("reset", head.as_str(), &json!("resync")));
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/redis/rds_cache"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (_, _, e) = live.next().await;
    assert_eq!(e["data"]["ref"], "rds_cache", "it goes on from the head");
}

/// A resource its product is still making shows `creating` on every canvas it's on, and the flip
/// to `ready` (or `failed`, with why) is one event; telling the same state again is none.
#[tokio::test]
async fn provisioning_flips_to_ready_in_the_feed_and_on_the_canvas() {
    let api = Api::new();
    let id = api.create("site").await["id"].as_str().unwrap().to_string();
    let repo = roll_workspace::Kind::Repo;
    // Told before the card is placed (an import starts with its create): the card arrives creating.
    api.ws.provisioning(repo, "acme/site", roll_workspace::Provisioning::Creating, None).unwrap();
    let start = api.head(None).await;
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/repo/acme%2Fsite"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (_, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    assert_eq!(p["resources"][0]["provisioning"]["state"], "creating", "{p}");

    api.ws.provisioning(repo, "acme/site", roll_workspace::Provisioning::Creating, None).unwrap();
    api.ws.provisioning(repo, "acme/site", roll_workspace::Provisioning::Ready, None).unwrap();
    api.ws.provisioning(repo, "acme/site", roll_workspace::Provisioning::Ready, None).unwrap();
    let (_, page) = api.feed(None, &start).await;
    let states: Vec<(String, Value)> = page["events"].as_array().unwrap().iter().map(|e| (e["kind"].as_str().unwrap().to_string(), e["data"]["provisioning"]["state"].clone().as_str().map_or_else(|| e["data"]["state"].clone(), |s| json!(s)))).collect();
    assert_eq!(states, vec![("resource.placed".into(), json!("creating")), ("resource.state".into(), json!("ready"))], "{page}");
    let (_, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    assert!(p["resources"][0].get("provisioning").is_none(), "ready: nothing kept {p}");

    api.ws.provisioning(roll_workspace::Kind::Service, "svc_web", roll_workspace::Provisioning::Creating, None).unwrap();
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/service/svc_web"), Some(json!({ "x": 300, "y": 0 }))).await;
    api.ws.provisioning(roll_workspace::Kind::Service, "svc_web", roll_workspace::Provisioning::Failed, Some("the build failed")).unwrap();
    let (_, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    let web = p["resources"].as_array().unwrap().iter().find(|r| r["ref"] == "svc_web").unwrap();
    assert_eq!((&web["provisioning"]["state"], &web["provisioning"]["error"]), (&json!("failed"), &json!("the build failed")));

    // A part of a resource (a search cluster's connector) changing state is an event on its canvas,
    // nothing kept; one on no canvas writes nothing.
    let head = api.head(None).await;
    api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/search/src_logs"), Some(json!({ "x": 600, "y": 0 }))).await;
    api.ws.resource_changed(roll_workspace::Kind::Search, "src_logs", json!({ "part": "connector", "id": "orders", "state": "copying", "count": 1200 })).unwrap();
    api.ws.resource_changed(roll_workspace::Kind::Search, "src_elsewhere", json!({ "part": "connector", "id": "x", "state": "failed", "reason": "gone" })).unwrap();
    let (_, page) = api.feed(None, &head).await;
    let e = page["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((page["events"].as_array().unwrap().len(), &e["kind"], &e["data"]["ref"], &e["data"]["state"], &e["data"]["count"]), (2, &json!("resource.changed"), &json!("src_logs"), &json!("copying"), &json!(1200)), "{page}");
}

/// A resource left `creating` (a crash between its product's commit and its tell) is asked about
/// after a while: ready or gone clears it, a product that can't tell leaves it for later.
#[tokio::test]
async fn the_sweep_settles_a_resource_left_creating() {
    let api = Api::new();
    let id = api.create("site").await["id"].as_str().unwrap().to_string();
    for (kind, r) in [("repo", "acme%2Fsite"), ("service", "svc_gone"), ("search", "src_slow")] {
        api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/{kind}/{r}"), Some(json!({ "x": 0, "y": 0 }))).await;
    }
    use roll_workspace::{Kind, Probe, Provisioning};
    for (k, r) in [(Kind::Repo, "acme/site"), (Kind::Service, "svc_gone"), (Kind::Search, "src_slow")] {
        api.ws.provisioning(k, r, Provisioning::Creating, None).unwrap();
    }
    api.ws.probe(Kind::Repo, Arc::new(|_| Probe::Ready));
    api.ws.probe(Kind::Service, Arc::new(|_| Probe::Gone));
    let start = api.head(None).await;
    // Not yet: nothing is stuck.
    assert_eq!(api.ws.sweep_provisioning(code_sql::now_ms()).unwrap(), 0);
    assert_eq!(api.ws.sweep_provisioning(code_sql::now_ms() + roll_workspace::feed::STUCK_MS + 1_000).unwrap(), 2);
    let (_, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    let state = |r: &str| p["resources"].as_array().unwrap().iter().find(|x| x["ref"] == r).unwrap()["provisioning"]["state"].clone();
    assert_eq!((state("acme/site"), state("svc_gone"), state("src_slow")), (Value::Null, Value::Null, json!("creating")), "{p}");
    let (_, page) = api.feed(None, &start).await;
    // Each settled one's card moves: ready, and gone (nothing to make any more).
    assert_eq!(kinds(&page), vec!["resource.state acme/site", "resource.state svc_gone"]);
    // The one its product can't tell about yet keeps when it started, and is asked again later.
    let started = p["resources"].as_array().unwrap().iter().find(|x| x["ref"] == "src_slow").unwrap()["provisioning"]["at"].clone();
    assert_eq!(api.ws.sweep_provisioning(code_sql::now_ms() + roll_workspace::feed::STUCK_MS + 2_000).unwrap(), 0);
    let (_, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    assert_eq!(p["resources"].as_array().unwrap().iter().find(|x| x["ref"] == "src_slow").unwrap()["provisioning"]["at"], started);
}

/// The sequencer under eight writers on two nodes (and two sequencers racing): a follower reading
/// as they write gets every event exactly once, each project's in the order it was written (run
/// on Postgres with `ROLL_CODE_TEST_DATABASE`).
#[test]
fn the_sequencer_hands_out_every_event_once_in_order_under_eight_writers() {
    use roll_workspace::{Actor, Credential, FeedQuery, Scope, Viewer, Workspace};
    let dir = tempfile::tempdir().unwrap();
    let target = code_sql::Target::Sqlite(dir.path().join("workspace.db"));
    let node = || Arc::new(Workspace::new(code_sql::Db::open_or_test(&target, "workspace").unwrap()).unwrap());
    let (a, b) = (node(), node());
    let projects: Vec<String> = (0..8).map(|i| a.create("", &format!("p{i}"), "", None).unwrap().id).collect();
    a.sequence().unwrap();
    // The follower's cursor before anything is written.
    let start = b.feed_page(&mut Viewer::new(Actor::operator(), Credential::Operator), &FeedQuery { latest: Some(1), ..Default::default() }).unwrap().next;
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    const EACH: usize = 25;
    let writers: Vec<_> = projects
        .iter()
        .enumerate()
        .map(|(w, p)| {
            let (ws, p) = (if w % 2 == 0 { a.clone() } else { b.clone() }, p.clone());
            std::thread::spawn(move || {
                for i in 0..EACH {
                    ws.place(Scope::All, &p, roll_workspace::Kind::Bucket, &format!("b{w}-{i}"), i as f64, 0.0).unwrap();
                }
            })
        })
        .collect();
    let sequencers: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .map(|ws| {
            let done = done.clone();
            std::thread::spawn(move || {
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    ws.sequence().unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            })
        })
        .collect();
    let follower = {
        let (ws, done) = (b.clone(), done.clone());
        std::thread::spawn(move || {
            let mut viewer = Viewer::new(Actor::operator(), Credential::Operator);
            let mut cursor = start;
            let mut seen = Vec::new();
            let mut quiet = 0;
            loop {
                let page = ws.feed_page(&mut viewer, &FeedQuery { after: Some(cursor.clone()), limit: Some(500), latest: None }).unwrap();
                let empty = page.events.is_empty();
                seen.extend(page.events);
                cursor = page.next;
                if done.load(std::sync::atomic::Ordering::SeqCst) && empty {
                    quiet += 1;
                    if quiet > 3 {
                        return seen;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
        })
    };
    for w in writers {
        w.join().unwrap();
    }
    a.sequence().unwrap();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    for s in sequencers {
        s.join().unwrap();
    }
    let seen = follower.join().unwrap();
    let placed: Vec<_> = seen.iter().filter(|e| e.kind == "resource.placed").collect();
    assert_eq!(placed.len(), projects.len() * EACH, "every event once");
    let cursors: std::collections::HashSet<_> = seen.iter().map(|e| e.cursor.clone()).collect();
    assert_eq!(cursors.len(), seen.len(), "nothing twice");
    for p in &projects {
        let xs: Vec<f64> = placed.iter().filter(|e| &e.project == p).map(|e| e.data["x"].as_f64().unwrap()).collect();
        assert_eq!(xs, (0..EACH).map(|i| i as f64).collect::<Vec<_>>(), "{p} in the order written");
    }
}

fn names(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn projects_are_created_listed_renamed_and_deleted() {
    let api = Api::new();
    let a = api.create("billing").await;
    let id = a["id"].as_str().unwrap();
    assert!(id.len() == 16 && id.starts_with("prj_") && id[4..].bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()), "{id}");
    assert_eq!(a["resources"], json!([]));
    assert!(a["created_at"].as_i64().unwrap() > 1_700_000_000_000, "unix ms");
    api.create("search").await;

    let (s, list) = api.call(Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!((s, names(&list)), (StatusCode::OK, vec!["billing", "search"]));

    let (s, p) = api.call(Method::PATCH, &format!("/v1/workspace/projects/{id}"), Some(json!({ "name": "payments" }))).await;
    assert_eq!((s, p["name"].as_str(), p["id"].as_str()), (StatusCode::OK, Some("payments"), Some(id)));
    let (s, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    assert_eq!((s, p["name"].as_str()), (StatusCode::OK, Some("payments")));

    // Its look: a description and an icon, changed alone; `null` brings the default back.
    assert_eq!((a["description"].as_str(), &a["icon"]), (Some(""), &Value::Null));
    let icon = json!({ "kind": "emoji", "emoji": "🧾", "color": "teal" });
    let (s, p) = api.call(Method::PATCH, &format!("/v1/workspace/projects/{id}"), Some(json!({ "description": "Invoices", "icon": icon }))).await;
    assert_eq!((s, p["name"].as_str(), p["description"].as_str(), &p["icon"]), (StatusCode::OK, Some("payments"), Some("Invoices"), &icon));
    let (s, p) = api.call(Method::PATCH, &format!("/v1/workspace/projects/{id}"), Some(json!({ "icon": null }))).await;
    assert_eq!((s, p["description"].as_str(), &p["icon"]), (StatusCode::OK, Some("Invoices"), &Value::Null));
    for bad in [json!({ "kind": "image", "url": "data:image/svg+xml;base64,PHN2Zz4=" }), json!({ "kind": "monogram", "color": "orange" })] {
        let (s, _) = api.call(Method::PATCH, &format!("/v1/workspace/projects/{id}"), Some(json!({ "icon": bad }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }

    let (s, _) = api.call(Method::DELETE, &format!("/v1/workspace/projects/{id}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, e) = api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(e["error"].is_string());
    let (_, list) = api.call(Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!(names(&list), vec!["search"]);
}

#[tokio::test]
async fn resources_are_added_moved_and_removed() {
    let api = Api::new();
    let a = api.create("web").await["id"].as_str().unwrap().to_string();
    let b = api.create("data").await["id"].as_str().unwrap().to_string();
    // A repo's ref is `owner/name`, one percent-encoded segment.
    let repo = |p: &str| format!("/v1/workspace/projects/{p}/resources/repo/acme%2Fsite");

    let (s, r) = api.call(Method::PUT, &repo(&a), Some(json!({ "x": 10, "y": -2.5 }))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!((r["kind"].as_str(), r["ref"].as_str(), r["x"].as_f64(), r["y"].as_f64()), (Some("repo"), Some("acme/site"), Some(10.0), Some(-2.5)));
    let added = r["added_at"].as_i64().unwrap();
    api.call(Method::PUT, &format!("/v1/workspace/projects/{a}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;

    // Moving on the canvas keeps when it was added.
    let (_, r) = api.call(Method::PUT, &repo(&a), Some(json!({ "x": 40, "y": 8 }))).await;
    assert_eq!((r["x"].as_f64(), r["added_at"].as_i64()), (Some(40.0), Some(added)));

    // Into another project, in one write: it leaves the first.
    let (s, _) = api.call(Method::PUT, &repo(&b), Some(json!({ "x": 1, "y": 2 }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, pa) = api.call(Method::GET, &format!("/v1/workspace/projects/{a}"), None).await;
    let (_, pb) = api.call(Method::GET, &format!("/v1/workspace/projects/{b}"), None).await;
    assert_eq!(pa["resources"].as_array().unwrap().iter().map(|r| r["ref"].as_str().unwrap()).collect::<Vec<_>>(), vec!["assets"]);
    assert_eq!(pb["resources"][0]["ref"], "acme/site");
    assert_eq!((pb["resources"][0]["x"].as_f64(), pb["resources"][0]["y"].as_f64()), (Some(1.0), Some(2.0)));

    // Removing it from a project it isn't in is a 404; from its own, a 204.
    let (s, _) = api.call(Method::DELETE, &repo(&a), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = api.call(Method::DELETE, &repo(&b), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, pb) = api.call(Method::GET, &format!("/v1/workspace/projects/{b}"), None).await;
    assert_eq!(pb["resources"], json!([]));

    // Moving cards changes where they stand and nothing else: one that isn't on this canvas is
    // named, never added or pulled over, and the others move all the same. The Secrets card too.
    api.call(Method::PUT, &repo(&b), Some(json!({ "x": 1, "y": 2 }))).await;
    let canvas = format!("/v1/workspace/projects/{a}/canvas");
    let to = json!({ "positions": { "bucket:assets": { "x": 7, "y": 9 }, "repo:acme/site": { "x": 5, "y": 5 }, "secrets": { "x": -3, "y": 4 } } });
    let (s, r) = api.call(Method::PATCH, &canvas, Some(to)).await;
    assert_eq!((s, r), (StatusCode::OK, json!({ "moved": ["bucket:assets", "secrets"], "missing": ["repo:acme/site"] })));
    let (_, pa) = api.call(Method::GET, &format!("/v1/workspace/projects/{a}"), None).await;
    let (_, pb) = api.call(Method::GET, &format!("/v1/workspace/projects/{b}"), None).await;
    assert_eq!((pa["resources"].as_array().unwrap().len(), &pa["resources"][0]["x"], &pa["secrets_at"]), (1, &json!(7.0), &json!({ "x": -3.0, "y": 4.0 })), "{pa}");
    assert_eq!((&pb["resources"][0]["x"], &pb["secrets_at"]), (&json!(1.0), &Value::Null), "{pb}");
    for bad in [json!({ "positions": {} }), json!({ "positions": { "bucket:assets": { "x": 1 } } }), json!({ "positions": { "bucket:assets": { "x": 1, "y": 1, "ref": "other" } } }), json!({ "positions": { "bucket:assets": { "x": 1, "y": 1 } }, "name": "new" })] {
        assert_eq!(api.call(Method::PATCH, &canvas, Some(bad.clone())).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }

    // A project that doesn't exist takes nothing.
    assert_eq!(api.call(Method::PATCH, "/v1/workspace/projects/prj_missing/canvas", Some(json!({ "positions": { "secrets": { "x": 1, "y": 1 } } }))).await.0, StatusCode::NOT_FOUND);
    let (s, _) = api.call(Method::PUT, &repo("prj_missing"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn duplicate_names_conflict_and_bad_input_is_rejected() {
    let api = Api::new();
    let id = api.create("api").await["id"].as_str().unwrap().to_string();
    let other = api.create("worker").await["id"].as_str().unwrap().to_string();

    let (s, e) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "api" }))).await;
    assert_eq!((s, e), (StatusCode::CONFLICT, json!({ "error": "a project named api exists" })));
    let (s, _) = api.call(Method::PATCH, &format!("/v1/workspace/projects/{other}"), Some(json!({ "name": "api" }))).await;
    assert_eq!(s, StatusCode::CONFLICT);

    for name in ["", "-api", "api-", "API", "a_b", &"a".repeat(49)] {
        let (s, e) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{name:?}");
        assert!(e["error"].is_string());
    }

    let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/vm/x"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(e["error"].as_str().unwrap().contains("vm"), "{e}");
    let (s, _) = api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/redis/{}", "r".repeat(201)), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/redis/db1"), Some(json!({ "x": "left", "y": 0 }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(e["error"].is_string());
}

#[tokio::test]
async fn users_see_only_their_own_projects() {
    let api = Api::new();
    let ops = api.create("web").await["id"].as_str().unwrap().to_string();
    let (s, mine) = api.call_as(Some("usr_a"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    assert_eq!((s, mine["owner"].as_str()), (StatusCode::CREATED, Some("usr_a")), "names are per owner");
    let mine = mine["id"].as_str().unwrap().to_string();
    // The same repo on two canvases: placing it on one doesn't move it off the other.
    let repo = |p: &str| format!("/v1/workspace/projects/{p}/resources/repo/a%2Fsite");
    api.call(Method::PUT, &repo(&ops), Some(json!({ "x": 0, "y": 0 }))).await;
    let (s, _) = api.call_as(Some("usr_a"), Method::PUT, &repo(&mine), Some(json!({ "x": 5, "y": 5 }))).await;
    assert_eq!(s, StatusCode::OK);

    let (_, list) = api.call_as(Some("usr_a"), Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!(list.as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect::<Vec<_>>(), vec![mine.as_str()]);
    for (m, path) in [(Method::GET, format!("/v1/workspace/projects/{ops}")), (Method::DELETE, format!("/v1/workspace/projects/{ops}")), (Method::PUT, repo(&ops))] {
        let (s, _) = api.call_as(Some("usr_b"), m.clone(), &path, Some(json!({ "x": 1, "y": 1 }))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{m} {path}: another owner's project");
    }
    let (_, all) = api.call(Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!(all.as_array().unwrap().len(), 2, "the operator sees every project");
    let (_, p) = api.call(Method::GET, &format!("/v1/workspace/projects/{ops}"), None).await;
    assert_eq!(p["resources"][0]["ref"], "a/site");
}

#[test]
fn projects_from_before_owners_become_the_operators() {
    // Both shapes production has had: the first tables, and those with a description and icon.
    for look in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let target = code_sql::Target::Sqlite(dir.path().join("workspace.db"));
        let db = code_sql::Db::open_or_test(&target, "workspace").unwrap();
        let columns = if look { ", description TEXT NOT NULL DEFAULT '', icon TEXT" } else { "" };
        db.ensure_schema(&format!(
            "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL{columns}) WITHOUT ROWID;
             CREATE TABLE resources (kind TEXT NOT NULL, ref TEXT NOT NULL, project_id TEXT NOT NULL, x REAL NOT NULL, y REAL NOT NULL, added_at INTEGER NOT NULL, PRIMARY KEY (kind, ref)) WITHOUT ROWID;
             CREATE INDEX resources_project ON resources (project_id);"
        ))
        .unwrap();
        db.execute("INSERT INTO projects (id, name, created_at) VALUES ('prj_old', 'billing', 1)", ()).unwrap();
        if look {
            db.execute(r#"UPDATE projects SET description = 'Invoices', icon = '{"kind":"emoji","emoji":"🧾"}'"#, ()).unwrap();
        }
        db.execute("INSERT INTO resources (kind, ref, project_id, x, y, added_at) VALUES ('bucket', 'assets', 'prj_old', 1, 2, 3)", ()).unwrap();
        let ws = roll_workspace::Workspace::new(db.clone()).unwrap();
        let list = ws.list(roll_workspace::Scope::All).unwrap();
        assert_eq!((list.len(), list[0].owner.as_str(), list[0].resources.len()), (1, "", 1));
        let kept = (list[0].description.as_str(), list[0].icon.clone());
        assert_eq!(kept, if look { ("Invoices", Some(json!({ "kind": "emoji", "emoji": "🧾" }))) } else { ("", None) });
        drop(ws);
        // Opening again finds the new tables and leaves them be.
        assert_eq!(roll_workspace::Workspace::new(db).unwrap().list(roll_workspace::Scope::All).unwrap().len(), 1);
    }
}

/// docs/members.md, "Lifecycle": invite, accept by the right address only, change a role, the
/// last owner, leave and remove; nobody grants more than they hold; every change is an event.
#[tokio::test]
async fn members_are_invited_changed_and_removed() {
    let api = Api::new();
    let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = events.clone();
    api.ws.on_event(Box::new(move |e| {
        seen.lock().unwrap().push(format!("{} {}", e.action, e.subject.as_deref().unwrap_or("-")));
        Ok(())
    }));
    let (s, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    assert_eq!((s, p["role"].as_str()), (StatusCode::CREATED, Some("owner")), "its maker is its owner");
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");

    // Invite bob as a developer: the link is in the answer once, never in the list.
    let (s, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "Bob@Example.com", "role": "developer" }))).await;
    assert_eq!((s, inv["email"].as_str(), inv["role"].as_str()), (StatusCode::CREATED, Some("bob@example.com"), Some("developer")), "{inv}");
    let url = inv["url"].as_str().unwrap();
    assert!(url.starts_with("https://roll.example/dashboard/invites?token=rlv_") && roll_auth::credentials::checksum_ok(url.split("token=").nth(1).unwrap()), "{url}");
    let token = url.split("token=").nth(1).unwrap().to_string();
    let (_, list) = api.call_as(Some("usr_ada"), Method::GET, &at("/invites"), None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains(&token) && list[0].get("url").is_none());

    // Until bob accepts, he's nobody here; carol can't take his invite.
    let (s, _) = api.call_as(Some("usr_bob"), Method::GET, &at(""), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = api.call_as(Some("usr_carol"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "an invite is for its address only");
    let (_, mine) = api.call_as(Some("usr_bob"), Method::GET, "/v1/workspace/invites", None).await;
    assert_eq!((mine.as_array().unwrap().len(), mine[0]["project_name"].as_str()), (1, Some("pay")));
    let (s, m) = api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    assert_eq!((s, m["role"].as_str(), m["user"].as_str()), (StatusCode::OK, Some("developer"), Some("usr_bob")), "{m}");
    let (s, _) = api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "used once");
    let (_, list) = api.call_as(Some("usr_bob"), Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!((list.as_array().unwrap().len(), list[0]["role"].as_str()), (1, Some("developer")));

    // Members' emails are for the project's admins.
    let (_, ms) = api.call_as(Some("usr_bob"), Method::GET, &at("/members"), None).await;
    assert_eq!(ms.as_array().unwrap().len(), 2);
    assert!(ms.as_array().unwrap().iter().all(|m| m.get("email").is_none()), "{ms}");
    let (_, ms) = api.call_as(Some("usr_ada"), Method::GET, &at("/members"), None).await;
    assert_eq!(ms[1]["email"].as_str(), Some("bob@example.com"));

    // A developer manages nobody.
    let (s, _) = api.call_as(Some("usr_bob"), Method::POST, &at("/invites"), Some(json!({ "email": "dan@example.com", "role": "viewer" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Carol joins as an admin: she manages up to admin, never an owner.
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "carol@example.com", "role": "admin" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_carol"), Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await;
    let (s, m) = api.call_as(Some("usr_carol"), Method::PATCH, &at("/members/usr_bob"), Some(json!({ "role": "developer", "environments": ["production"] }))).await;
    assert_eq!((s, &m["environments"]), (StatusCode::OK, &json!(["production"])), "{m}");
    for (body, who) in [(json!({ "role": "owner" }), "usr_bob"), (json!({ "role": "viewer" }), "usr_ada")] {
        let (s, e) = api.call_as(Some("usr_carol"), Method::PATCH, &at(&format!("/members/{who}")), Some(body)).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "an admin can't make or change an owner: {e}");
    }
    let (s, _) = api.call_as(Some("usr_carol"), Method::POST, &at("/invites"), Some(json!({ "email": "dan@example.com", "role": "owner" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = api.call_as(Some("usr_carol"), Method::DELETE, &at("/members/usr_ada"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // The last owner can't leave or be demoted until there's another.
    let (s, e) = api.call_as(Some("usr_ada"), Method::DELETE, &at("/members/me"), None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("last_owner")));
    let (s, e) = api.call_as(Some("usr_ada"), Method::PATCH, &at("/members/usr_ada"), Some(json!({ "role": "admin" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("last_owner")));
    let (s, _) = api.call_as(Some("usr_ada"), Method::PATCH, &at("/members/usr_carol"), Some(json!({ "role": "owner" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = api.call_as(Some("usr_ada"), Method::DELETE, &at("/members/me"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = api.call_as(Some("usr_ada"), Method::GET, &at(""), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "gone at once");
    let (s, _) = api.call_as(Some("usr_carol"), Method::DELETE, &at("/members/usr_bob"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, ms) = api.call_as(Some("usr_carol"), Method::GET, &at("/members"), None).await;
    assert_eq!(ms.as_array().unwrap().iter().map(|m| m["user"].as_str().unwrap()).collect::<Vec<_>>(), vec!["usr_carol"]);

    assert_eq!(
        *events.lock().unwrap(),
        [
            "member.invite -", "member.accept usr_bob", "member.invite -", "member.accept usr_carol", "member.role usr_bob",
            "member.role usr_carol", "member.leave usr_ada", "member.remove usr_bob",
        ]
    );

    // The operator's projects take members too (D8), and their owner is the operator.
    let ops = api.create("shared").await["id"].as_str().unwrap().to_string();
    let (s, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{ops}/invites"), Some(json!({ "email": "bob@example.com", "role": "viewer" }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    let (s, _) = api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{t}/decline"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

/// docs/members.md, "Invite and accept": whoever is invited answers it from their list, by its id. To
/// anybody else that id is one that doesn't exist, whatever is wrong with the invite.
#[tokio::test]
async fn an_invite_is_answered_by_its_id_only_by_whom_its_for() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let at = format!("/v1/workspace/projects/{}/invites", p["id"].as_str().unwrap());
    for who in ["bob", "dan"] {
        assert_eq!(api.call_as(Some("usr_ada"), Method::POST, &at, Some(json!({ "email": format!("{who}@example.com"), "role": "developer" }))).await.0, StatusCode::CREATED);
    }
    // Fay's was made with a token that has been revoked since.
    let ci = Arc::new(Revocable::default());
    api.ws.set_grants(ci.clone());
    let mut req = axum::http::Request::builder().method(Method::POST).uri(&at).header("content-type", "application/json").body(axum::body::Body::from(json!({ "email": "fay@example.com", "role": "admin" }).to_string())).unwrap();
    req.extensions_mut().insert(roll_auth::Grants::grant(&*ci, "tok_ci").unwrap());
    assert_eq!(api.router.clone().oneshot(req).await.unwrap().status(), StatusCode::CREATED);
    *ci.0.lock().unwrap() = true;

    let theirs = async |who: &str| {
        let (_, list) = api.call_as(Some(who), Method::GET, "/v1/workspace/invites", None).await;
        assert_eq!(list.as_array().unwrap().len(), 1, "{who}: {list}");
        // Fay's came from a token of nobody's.
        assert_eq!(list[0].get("inviter"), Some(&if who == "usr_fay" { Value::Null } else { json!("ada") }), "{list}");
        list[0]["id"].as_str().unwrap().to_string()
    };
    let does = async |who: &str, id: &str, what: &str| api.call_as(Some(who), Method::POST, &format!("/v1/workspace/invites/{id}/{what}"), None).await;
    let (bob, dan, fay) = (theirs("usr_bob").await, theirs("usr_dan").await, theirs("usr_fay").await);

    let none = does("usr_carol", "pin_nobodys", "accept").await;
    assert_eq!(none.0, StatusCode::NOT_FOUND);
    for id in [&bob, &fay] {
        for what in ["accept", "decline"] {
            assert_eq!(does("usr_carol", id, what).await, none, "carol learns nothing of somebody else's invite: {what}");
        }
    }
    assert_eq!(does("usr_fay", &fay, "accept").await.0, StatusCode::FORBIDDEN, "whoever invited fay may give no role any more");
    let (s, m) = does("usr_bob", &bob, "accept").await;
    assert_eq!((s, m["user"].as_str(), m["role"].as_str()), (StatusCode::OK, Some("usr_bob"), Some("developer")), "{m}");
    assert_eq!(does("usr_bob", &bob, "accept").await, none, "used once");
    assert_eq!(does("usr_dan", &dan, "decline").await.0, StatusCode::NO_CONTENT);
    assert_eq!(does("usr_dan", &dan, "accept").await, none);
}

/// `workspace-members`: every project a person made before members makes them its owner.
#[test]
fn makers_become_owners() {
    let dir = tempfile::tempdir().unwrap();
    let target = code_sql::Target::Sqlite(dir.path().join("workspace.db"));
    let db = code_sql::Db::open_or_test(&target, "workspace").unwrap();
    db.ensure_schema(
        "CREATE TABLE projects (id TEXT PRIMARY KEY, owner TEXT NOT NULL DEFAULT '', name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', icon TEXT, created_at INTEGER NOT NULL, UNIQUE (owner, name)) WITHOUT ROWID;
         CREATE TABLE resources (owner TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL, ref TEXT NOT NULL, project_id TEXT NOT NULL, x REAL NOT NULL, y REAL NOT NULL, added_at INTEGER NOT NULL, PRIMARY KEY (owner, kind, ref)) WITHOUT ROWID;",
    )
    .unwrap();
    db.execute("INSERT INTO projects (id, owner, name, created_at) VALUES ('prj_mine', 'usr_ada', 'web', 1), ('prj_ops', '', 'web', 2)", ()).unwrap();
    let ws = roll_workspace::Workspace::new(db).unwrap();
    let m = ws.memberships_of("usr_ada").unwrap();
    assert_eq!((m.len(), m[0].project.as_str(), m[0].role), (1, "prj_mine", roll_auth::roles::Role::Owner));
    assert_eq!(ws.owners_of("prj_ops").unwrap(), Vec::<String>::new(), "the operator's projects get no members");
}

/// The security review's finding 5: a home is kept only for an id a product never gives out
/// again, and goes when the product deletes the resource, so nothing made later under the same
/// ref inherits a project's trust.
#[tokio::test]
async fn homes_are_kept_only_for_ids_never_given_out_again() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (s, _) = api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/homes/redis/rdb_1"), None).await;
    assert_eq!(s, StatusCode::OK);
    let project = api.ws.get(roll_workspace::Scope::All, &id).unwrap();
    assert!(api.ws.trusts(&project, roll_workspace::Kind::Redis, "rdb_1"));
    // Deleted by its product: the home goes, so a new `rdb_1` (were one ever made) is a stranger.
    api.ws.forget_resource(roll_workspace::Kind::Redis, "rdb_1").unwrap();
    assert_eq!(api.ws.home_of(roll_workspace::Kind::Redis, "rdb_1").unwrap(), None);
    assert!(!api.ws.trusts(&project, roll_workspace::Kind::Redis, "rdb_1"));
    // A bucket goes by a name someone else can make again: no home, by anyone.
    let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/homes/bucket/acme-prod"), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(!api.ws.trusts(&project, roll_workspace::Kind::Bucket, "acme-prod"));
}

/// A home whose resource is still a person's own (from before members, or a hand-over not done
/// yet) gives its project nothing, and moves only with that person or the operator: an owner of
/// both projects can't move it to have the other project trust it.
#[tokio::test]
async fn a_home_still_a_persons_own_grants_nothing_and_moves_only_with_them() {
    let api = Api::new();
    api.ws.set_owners(std::sync::Arc::new(OwnedByX));
    let mut ids = Vec::new();
    for name in ["f", "g"] {
        let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await;
        ids.push(p["id"].as_str().unwrap().to_string());
    }
    let (f, g) = (&ids[0], &ids[1]);
    let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/projects/{f}/homes/search/cl_x"), None).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let project = api.ws.get(roll_workspace::Scope::All, f).unwrap();
    assert!(!api.ws.trusts(&project, roll_workspace::Kind::Search, "cl_x"), "an unsettled home grants nothing");
    let (s, e) = api.call_as(Some("usr_ada"), Method::PUT, &format!("/v1/workspace/projects/{g}/homes/search/cl_x"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    assert_eq!(api.ws.home_of(roll_workspace::Kind::Search, "cl_x").unwrap().as_deref(), Some(f.as_str()));
    // The operator moves it (what it does with it then is the product's: a hand-over).
    let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/projects/{g}/homes/search/cl_x"), None).await;
    assert_eq!(s, StatusCode::OK, "{e}");
}

/// What a project's answer says of each card's resource, by its ref: where it's at home, and
/// whether another project shows it too. Someone in both projects is told of the other one. Someone
/// in one of them, or a token for one of them, gets the same answer for what the other project has
/// as for what nobody has.
#[tokio::test]
async fn a_card_says_where_its_resource_belongs_only_to_who_sees_that_project() {
    let api = Api::new();
    let mut ids = Vec::new();
    for (who, name) in [("usr_ada", "shop"), ("usr_zoe", "lab")] {
        let (_, p) = api.call_as(Some(who), Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await;
        ids.push(p["id"].as_str().unwrap().to_string());
    }
    let (shop, lab) = (&ids[0], &ids[1]);
    // `usr_maya` is an admin of shop and looks at lab; `usr_lee` develops in shop alone.
    for (owner, id, who, role) in [("usr_ada", shop, "maya", "admin"), ("usr_zoe", lab, "maya", "viewer"), ("usr_ada", shop, "lee", "developer")] {
        let (_, inv) = api.call_as(Some(owner), Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": format!("{who}@example.com"), "role": role }))).await;
        let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(api.call_as(Some(&format!("usr_{who}")), Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    }
    // The operator puts them there.
    for (id, card) in [
        (shop, "redis/rdb_here"),
        (shop, "redis/rdb_theirs"),
        (shop, "search/cl_theirs"),
        (shop, "redis/rdb_both"),
        (shop, "redis/rdb_alone"),
        (shop, "service/svc_web"),
        (shop, "bucket/assets"),
        (lab, "redis/rdb_theirs"),
        (lab, "redis/rdb_both"),
        (lab, "bucket/assets"),
    ] {
        let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/resources/{card}"), Some(json!({ "x": 1.5, "y": 0 }))).await;
        assert_eq!(s, StatusCode::OK, "{card}: {e}");
    }
    for (id, card) in [(shop, "redis/rdb_here"), (lab, "redis/rdb_theirs"), (lab, "search/cl_theirs")] {
        assert_eq!(api.call(Method::PUT, &format!("/v1/workspace/projects/{id}/homes/{card}"), None).await.0, StatusCode::OK, "{card}");
    }
    let said = |p: &Value| -> Value {
        let of = |r: &Value| (r["ref"].as_str().unwrap().to_string(), r.as_object().unwrap().iter().filter(|(k, _)| ["home", "shared"].contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect::<Value>());
        p["resources"].as_array().unwrap().iter().map(of).collect()
    };
    let at = format!("/v1/workspace/projects/{shop}");

    let (_, p) = api.call(Method::GET, &at, None).await;
    let operator = json!({
        "rdb_here": { "home": "here", "shared": false },
        "rdb_theirs": { "home": "elsewhere", "shared": true },
        "cl_theirs": { "home": "elsewhere", "shared": false },
        "rdb_both": { "home": "nowhere", "shared": true },
        "rdb_alone": { "home": "nowhere", "shared": false },
        "svc_web": { "shared": false },
        "assets": { "shared": true },
    });
    assert_eq!(said(&p), operator);
    let card = p["resources"].as_array().unwrap().iter().find(|r| r["ref"] == "rdb_here").unwrap();
    assert_eq!((&card["kind"], &card["x"]), (&json!("redis"), &json!(1.5)), "the card itself as before");

    // In both: told of what lab has, never that nobody else has something.
    let (_, p) = api.call_as(Some("usr_maya"), Method::GET, &at, None).await;
    let both = json!({
        "rdb_here": { "home": "here" },
        "rdb_theirs": { "home": "elsewhere", "shared": true },
        "cl_theirs": { "home": "elsewhere" },
        "rdb_both": { "shared": true },
        "rdb_alone": {},
        "svc_web": {},
        "assets": { "shared": true },
    });
    assert_eq!(said(&p), both);

    // Only in shop, as its owner too: what lab has reads as what nobody has.
    let alone = json!({ "rdb_here": { "home": "here" }, "rdb_theirs": {}, "cl_theirs": {}, "rdb_both": {}, "rdb_alone": {}, "svc_web": {}, "assets": {} });
    for who in ["usr_lee", "usr_ada"] {
        let (_, p) = api.call_as(Some(who), Method::GET, &at, None).await;
        assert_eq!(said(&p), alone, "{who}");
    }
    // The list and a change of the project say the same.
    let (_, l) = api.call_as(Some("usr_maya"), Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!(said(l.as_array().unwrap().iter().find(|p| p["id"] == **shop).unwrap()), both);
    let (_, p) = api.call_as(Some("usr_maya"), Method::PATCH, &at, Some(json!({ "description": "the shop" }))).await;
    assert_eq!(said(&p), both);

    // `usr_maya`'s own token for shop, within their session: lab isn't its to hear of.
    let mut req = api.signed(Some("usr_maya"), Request::builder().uri(&at).body(Body::empty()).unwrap());
    let session = req.extensions().get::<roll_auth::Grant>().unwrap().clone();
    let only: roll_auth::scope::Scope = serde_json::from_value(json!([{ "product": "*", "resources": [{ "project": shop }], "actions": { "read": "allow" } }])).unwrap();
    req.extensions_mut().insert(roll_auth::Grant { id: "tok_shop".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(only), ..session.clone() });
    req.extensions_mut().insert(roll_auth::SessionGrant(session));
    let resp = api.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let p: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(said(&p), alone);
}

/// `cl_x` is `usr_x`'s own, a person's.
struct OwnedByX;

impl roll_workspace::Owners for OwnedByX {
    fn trusts(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> bool {
        self.owns(user, kind, r#ref)
    }
    fn owns(&self, user: &str, _: roll_workspace::Kind, r#ref: &str) -> bool {
        user == "usr_x" && r#ref == "cl_x"
    }
    fn has_person_owner(&self, _: roll_workspace::Kind, r#ref: &str) -> bool {
        r#ref == "cl_x"
    }
}

/// Nobody's account can be read just now, nor whether a search cluster is still a person's.
struct Unread;

impl roll_workspace::Owners for Unread {
    fn trusts(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
    fn owns(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
    fn trusts_read(&self, user: &str, kind: roll_workspace::Kind, _: &str) -> roll_workspace::Result<bool> {
        match kind {
            roll_workspace::Kind::Search => Ok(false),
            _ => Err(roll_workspace::Error::Internal(format!("who {user} is can't be read"))),
        }
    }
    fn has_person_owner_read(&self, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<bool> {
        match kind {
            roll_workspace::Kind::Search => Err(roll_workspace::Error::Internal(format!("whose {ref} is can't be read"))),
            _ => Ok(false),
        }
    }
}

/// Whether a project stands for a resource, for who acts on a no (roll apps' links): an owner's
/// account that can't be read is an error, never a no, and a home answers without it, unless
/// whether its resource is still a person's can't be read. A project that's gone is a no only once
/// the resource is at home in another.
#[tokio::test]
async fn a_no_is_told_from_no_answer_to_what_a_project_stands_for() {
    use roll_workspace::Kind;
    let api = Api::new();
    let [f, g] = ["f", "g"].map(|n| api.ws.create("usr_ada", n, "", None).unwrap().id);
    let home = |p: &str| api.ws.set_home(&roll_workspace::Actor::operator(), p, Kind::Postgres, "prj_1", false).unwrap();
    home(&f);
    api.ws.set_home(&roll_workspace::Actor::operator(), &f, Kind::Search, "cl_1", false).unwrap();
    assert!(matches!((api.ws.trusts_read(&f, Kind::Postgres, "prj_1"), api.ws.trusts_read(&g, Kind::Postgres, "prj_1")), (Ok(true), Ok(false))));
    api.ws.set_owners(std::sync::Arc::new(Unread));
    assert!(api.ws.trusts_read(&f, Kind::Postgres, "prj_1").unwrap());
    api.ws.trusts_read(&g, Kind::Postgres, "prj_1").unwrap_err();
    assert!(!api.ws.trusts(&api.ws.get(roll_workspace::Scope::All, &g).unwrap(), Kind::Postgres, "prj_1"), "everyone else takes it for a no");
    api.ws.trusts_read(&f, Kind::Search, "cl_1").unwrap_err();
    assert!(!api.ws.trusts_read(&g, Kind::Search, "cl_1").unwrap(), "at home in another");
    api.ws.trusts_read("wp_gone", Kind::Postgres, "prj_none").unwrap_err();
    assert!(!api.ws.trusts_read("wp_gone", Kind::Postgres, "prj_1").unwrap());
}

/// roll-access as far as an invite's inviter goes: the operator's token `tok_ci`, every rule, until
/// it's revoked.
#[derive(Default)]
struct Revocable(std::sync::Mutex<bool>);

impl roll_auth::Grants for Revocable {
    fn grant(&self, id: &str) -> Option<roll_auth::Grant> {
        let all: roll_auth::scope::Scope = serde_json::from_value(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "admin": "allow", "delete": "allow", "reveal": "allow", "deploy": "allow", "scan": "allow" } }])).unwrap();
        (id == "tok_ci" && !*self.0.lock().unwrap()).then(|| roll_auth::Grant { id: id.into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(all), user: None, ask_otherwise: false, consented: false })
    }
}

/// What an admin account is to `Owners`: anything (`trusts`), but nothing of its own (`owns`).
struct AdminEverything;

impl roll_workspace::Owners for AdminEverything {
    fn trusts(&self, user: &str, _: roll_workspace::Kind, _: &str) -> bool {
        user == "usr_root"
    }
    fn owns(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
}

/// The re-review (docs/members.md, "Lifecycle"): an invite never gives more than its inviter can
/// when it's accepted, and goes when their role no longer gives it; a re-invite never quietly
/// takes a higher invite away; an admin account made an owner of someone's project adds nothing of
/// its own; a deleted account leaves every project and its invites go, each audited.
#[tokio::test]
async fn invites_follow_their_inviter_and_admin_owners_add_nothing() {
    let api = Api::new();
    api.ws.set_owners(std::sync::Arc::new(AdminEverything));
    let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = events.clone();
    api.ws.on_event(Box::new(move |e| {
        seen.lock().unwrap().push(format!("{} {}", e.action, e.subject.as_deref().unwrap_or("-")));
        Ok(())
    }));
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    let join = |who: &'static str, role: &'static str| {
        let (api, at) = (&api, at(""));
        async move {
            let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &format!("{at}/invites"), Some(json!({ "email": format!("{who}@example.com"), "role": role }))).await;
            let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
            assert_eq!(api.call_as(Some(&format!("usr_{who}")), Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
        }
    };
    join("cat", "admin").await;

    // Cat invites two people; then she's demoted: what her role no longer gives goes, at once.
    let (s, inv) = api.call_as(Some("usr_cat"), Method::POST, &at("/invites"), Some(json!({ "email": "dan@example.com", "role": "admin" }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let dan = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    // Re-inviting an address replaces its pending invite only for someone who may give that
    // invite's role: an admin can't quietly swap an owner's invite for a viewer's.
    let (_, owner_inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "eve@example.com", "role": "owner" }))).await;
    let (s, e) = api.call_as(Some("usr_cat"), Method::POST, &at("/invites"), Some(json!({ "email": "eve@example.com", "role": "viewer" }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "a re-invite can't take an owner's invite away: {e}");
    assert!(owner_inv["id"].is_string());
    assert_eq!(api.call_as(Some("usr_ada"), Method::PATCH, &at("/members/usr_cat"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
    let (_, pending) = api.call_as(Some("usr_ada"), Method::GET, &at("/invites"), None).await;
    let emails: Vec<&str> = pending.as_array().unwrap().iter().map(|i| i["email"].as_str().unwrap()).collect();
    assert_eq!(emails, ["eve@example.com"], "cat's invite went with her role");
    assert_eq!(api.call_as(Some("usr_dan"), Method::POST, &format!("/v1/workspace/invites/{dan}/accept"), None).await.0, StatusCode::NOT_FOUND);

    // An invite whose inviter can no longer give it isn't accepted: checked again at accept time
    // (here, the operator's token that made it was revoked meanwhile).
    let ci = Arc::new(Revocable::default());
    api.ws.set_grants(ci.clone());
    let mut req = axum::http::Request::builder().method(Method::POST).uri(at("/invites")).header("content-type", "application/json").body(axum::body::Body::from(json!({ "email": "fay@example.com", "role": "admin" }).to_string())).unwrap();
    req.extensions_mut().insert(roll_auth::Grants::grant(&*ci, "tok_ci").unwrap());
    let resp = api.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let inv: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let fay = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    *ci.0.lock().unwrap() = true;
    let (s, e) = api.call_as(Some("usr_fay"), Method::POST, &format!("/v1/workspace/invites/{fay}/accept"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");

    // An admin account made an owner of ada's project adds nothing of its own to what it trusts.
    join("root", "owner").await;
    let project = api.ws.get(roll_workspace::Scope::All, &id).unwrap();
    assert!(!api.ws.trusts(&project, roll_workspace::Kind::Bucket, "anyone-elses"));

    // Root deletes their account: they leave, and their pending invites go, each in the audit.
    let (_, inv) = api.call_as(Some("usr_root"), Method::POST, &at("/invites"), Some(json!({ "email": "gus@example.com", "role": "viewer" }))).await;
    assert!(inv["id"].is_string(), "{inv}");
    assert_eq!(api.ws.forget_person("usr_root", None).unwrap(), 1);
    assert_eq!(api.ws.role_in(&id, "usr_root").unwrap(), None);
    let log = events.lock().unwrap().clone();
    assert!(log.contains(&"member.remove usr_root".to_string()) && log.contains(&"member.invite_revoke usr_root".to_string()), "{log:?}");
    assert!(log.contains(&"member.invite_revoke usr_cat".to_string()), "cat's demotion revoked hers: {log:?}");
}

/// docs/members-v1-1.md, "Groups": a group's role reaches its people on their next request, roles add
/// up, a group never holds owner, only the operator or a project admin who is in the group gives
/// it a role, a SCIM group's members are its provider's, and taking someone out (or the role away)
/// cuts them off at once, with one `group.lost` per person for what follows.
#[tokio::test]
async fn groups_hold_roles_that_add_up_and_go_at_once() {
    let api = Api::new();
    let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ev = events.clone();
    api.ws.on_event(Box::new(move |e| {
        ev.lock().unwrap().push(format!("{} {}", e.action, e.subject.as_deref().unwrap_or("-")));
        Ok(())
    }));
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    // Groups are the operator's: a person can't make one (D12).
    assert_eq!(api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/groups", Some(json!({ "name": "eng" }))).await.0, StatusCode::FORBIDDEN);
    let (s, g) = api.call(Method::POST, "/v1/workspace/groups", Some(json!({ "name": "eng" }))).await;
    assert_eq!((s, g["source"].as_str()), (StatusCode::CREATED, Some("roll")), "{g}");
    let eng = g["id"].as_str().unwrap().to_string();
    for who in ["usr_bob", "usr_cat"] {
        assert_eq!(api.call(Method::PUT, &format!("/v1/workspace/groups/{eng}/members/{who}"), None).await.0, StatusCode::NO_CONTENT);
    }
    // Ada (an owner, not in eng) can't give it a role; once she's in it, she can. Never owner.
    let role = at(&format!("/groups/{eng}"));
    let (s, e) = api.call_as(Some("usr_ada"), Method::PUT, &role, Some(json!({ "role": "developer" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{e}");
    assert_eq!(api.call(Method::PUT, &format!("/v1/workspace/groups/{eng}/members/usr_ada"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.call_as(Some("usr_ada"), Method::PUT, &role, Some(json!({ "role": "owner" }))).await.0, StatusCode::BAD_REQUEST, "a group never holds owner");
    let (s, r) = api.call_as(Some("usr_ada"), Method::PUT, &role, Some(json!({ "role": "developer" }))).await;
    assert_eq!((s, r["role"].as_str(), r["members"].as_i64()), (StatusCode::OK, Some("developer"), Some(3)), "{r}");
    // Bob reaches the project now, through the group alone; ada is still its only owner.
    let (s, p) = api.call_as(Some("usr_bob"), Method::GET, &at(""), None).await;
    assert_eq!((s, p["role"].as_str()), (StatusCode::OK, Some("developer")), "{p}");
    let (_, list) = api.call_as(Some("usr_bob"), Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!(names(&list), vec!["shop"]);
    assert_eq!(api.ws.owners_of(&id).unwrap(), vec!["usr_ada".to_string()]);
    // Roles add up: cat, a viewer in her own right, is a developer through the group; an admin
    // group role on top makes bob an admin.
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "cat@example.com", "role": "viewer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.call_as(Some("usr_cat"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    assert_eq!(api.ws.role_in(&id, "usr_cat").unwrap(), Some(roll_auth::roles::Role::Developer));
    assert_eq!(api.ws.direct_role(&id, "usr_cat").unwrap(), Some(roll_auth::roles::Role::Viewer));
    // A SCIM group: its provider keeps its members, roll gives it roles.
    let (ops, _) = api.ws.scim_create("sso_acme", "ops", Some("okta-1"), &["usr_bob".into()]).unwrap();
    assert_eq!(api.call(Method::PUT, &format!("/v1/workspace/groups/{}/members/usr_cat", ops.id), None).await.1["code"], "managed");
    assert_eq!(api.call(Method::PUT, &at(&format!("/groups/{}", ops.id)), Some(json!({ "role": "admin" }))).await.0, StatusCode::OK);
    assert_eq!(api.ws.role_in(&id, "usr_bob").unwrap(), Some(roll_auth::roles::Role::Admin));
    // An admin only through groups can't make that his own by inviting himself, nor leave as if
    // he were a member (the groups decide).
    let (s, e) = api.call_as(Some("usr_bob"), Method::POST, &at("/invites"), Some(json!({ "email": "bob@example.com", "role": "admin" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    let (s, e) = api.call_as(Some("usr_bob"), Method::DELETE, &at("/members/me"), None).await;
    assert!(s == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("eng"), "{s} {e}");
    // A scoped token is never D11's operator, whatever its rules.
    let everything = roll_auth::roles::session_scope(&[roll_auth::roles::Membership { project: id.clone(), role: roll_auth::roles::Role::Owner, environments: None }]);
    let token = roll_workspace::Actor { id: "token:tok_ops".into(), grant: Some(everything), ..Default::default() };
    assert!(matches!(api.ws.set_group_role(&token, &id, &ops.id, "viewer", None), Err(roll_workspace::Error::Forbidden(_))));
    // Cat sees the group she is in, not one that only has a role on a project she doesn't manage.
    let (_, mine) = api.call_as(Some("usr_cat"), Method::GET, "/v1/workspace/groups", None).await;
    assert_eq!(mine.as_array().unwrap().iter().map(|g| g["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["eng"]);
    assert_eq!(api.call_as(Some("usr_cat"), Method::GET, &format!("/v1/workspace/groups/{}", ops.id), None).await.0, StatusCode::NOT_FOUND);

    // The provider takes bob out of ops: he's a developer again at once, and one `group.lost`
    // follows for him. Out of eng too, he doesn't reach the project at all.
    events.lock().unwrap().clear();
    let n = api.ws.scim_patch("sso_acme", &ops.id, &[roll_workspace::GroupOp::RemoveMembers(vec!["usr_bob".into()])]).unwrap();
    assert_eq!(n.removed, 1);
    api.ws.drain_events(10);
    assert_eq!(api.ws.role_in(&id, "usr_bob").unwrap(), Some(roll_auth::roles::Role::Developer));
    assert!(events.lock().unwrap().contains(&"group.lost usr_bob".to_string()), "{:?}", events.lock().unwrap());
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/groups/{eng}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.call_as(Some("usr_bob"), Method::GET, &at(""), None).await.0, StatusCode::NOT_FOUND);
    // Eng's role taken away: cat is back to her own viewer, and each of its people gets a
    // `group.lost` once the group's event fans out.
    events.lock().unwrap().clear();
    assert_eq!(api.call_as(Some("usr_ada"), Method::DELETE, &role, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.ws.role_in(&id, "usr_cat").unwrap(), Some(roll_auth::roles::Role::Viewer));
    api.ws.drain_events(10);
    // Cat lost the developer role; ada, an owner in her own right, lost nothing and gets none.
    let log = events.lock().unwrap().clone();
    assert!(log.contains(&"group.lost usr_cat".to_string()) && !log.contains(&"group.lost usr_ada".to_string()) && log.contains(&"group.role_remove -".to_string()), "{log:?}");
}

/// docs/members-v1-1.md, "When a group loses a role": a big group's fan-out never holds up a
/// member's own removal (what ends their shares and leases): members' events are claimed first,
/// and a request runs one round of the outbox, leaving the rest to rolld's tick.
#[tokio::test]
async fn a_big_groups_fan_out_never_holds_up_a_removal() {
    let api = Api::new();
    let order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let o = order.clone();
    api.ws.on_event(Box::new(move |e| {
        o.lock().unwrap().push(e.action.clone());
        Ok(())
    }));
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "big" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let people: Vec<String> = (0..300).map(|i| format!("usr_p{i:03}")).collect();
    let (g, _) = api.ws.scim_create("sso_acme", "everyone", None, &people).unwrap();
    api.ws.set_group_role(&roll_workspace::Actor::operator(), &id, &g.id, "viewer", None).unwrap();
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": "bob@example.com", "role": "viewer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    order.lock().unwrap().clear();
    // The provider deletes the group (300 people to fan out), then ada removes bob.
    api.ws.scim_delete("sso_acme", &g.id).unwrap();
    assert_eq!(api.call_as(Some("usr_ada"), Method::DELETE, &format!("/v1/workspace/projects/{id}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    api.ws.drain_events(100);
    let log = order.lock().unwrap().clone();
    let removal = log.iter().position(|a| a == "member.remove").expect("the removal ran");
    let lost = log.iter().filter(|a| *a == "group.lost").count();
    assert_eq!(lost, 300, "one per person, not per person and project");
    assert!(removal < 60, "the removal waited behind {removal} events of the group's: {:?}", &log[..removal.min(10)]);
}

#[tokio::test]
async fn a_product_may_refuse_a_delete_and_a_deleted_project_comes_back_with_its_canvas_and_members() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    let (s, _) = api.call(Method::PUT, &at("/resources/bucket/assets"), Some(json!({ "x": 1, "y": 2 }))).await;
    assert_eq!(s, StatusCode::OK);
    // Bob a member, carol still invited.
    async fn invite(api: &Api, path: &str, email: &str, role: &str) -> String {
        let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, path, Some(json!({ "email": email, "role": role }))).await;
        inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string()
    }
    let bob = invite(&api, &at("/invites"), "bob@example.com", "developer").await;
    assert_eq!(api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{bob}/accept"), None).await.0, StatusCode::OK);
    let carol = invite(&api, &at("/invites"), "carol@example.com", "viewer").await;
    // Two groups with roles: dan through one, eve through one deleted while the project is.
    let mut groups = vec![];
    for (name, who) in [("ops", "usr_dan"), ("temp", "usr_eve")] {
        let (_, g) = api.call(Method::POST, "/v1/workspace/groups", Some(json!({ "name": name }))).await;
        let g = g["id"].as_str().unwrap().to_string();
        api.call(Method::PUT, &format!("/v1/workspace/groups/{g}/members/{who}"), None).await;
        assert_eq!(api.call(Method::PUT, &at(&format!("/groups/{g}")), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
        groups.push(g);
    }

    // A product's no, answered as it gave it, until the request carries what it asks for.
    api.ws.before_delete(Box::new(|d| match d.request.uri.query() {
        Some("confirm=shop") => Ok(()),
        _ => Err(roll_workspace::Refusal { status: 409, code: "holds_things".into(), message: format!("{} holds things", d.project.name) }),
    }));
    let told = Arc::new(std::sync::Mutex::new(vec![]));
    let t = told.clone();
    api.ws.on_delete(Box::new(move |d| t.lock().unwrap().push(d.project.id.clone())));
    // What it's still home to, asked beforehand: who may delete it is told, nobody else.
    api.ws.asks_home(Box::new(|p| Ok(vec![roll_workspace::StillHome { kind: roll_workspace::Kind::Redis, r#ref: "rdb_1".into(), name: format!("{}-cache", p.name) }])));
    let homes = async |who: &str| api.call_as(Some(who), Method::GET, &at("/homes"), None).await;
    assert_eq!(homes("usr_ada").await, (StatusCode::OK, json!([{ "kind": "redis", "ref": "rdb_1", "name": "shop-cache" }])));
    assert_eq!(homes("usr_bob").await.0, StatusCode::FORBIDDEN, "a developer");
    assert_eq!(homes("usr_carol").await.0, StatusCode::NOT_FOUND, "not in it");
    let (s, e) = api.call_as(Some("usr_ada"), Method::DELETE, &at(""), None).await;
    assert_eq!((s, e["code"].as_str(), e["error"].as_str()), (StatusCode::CONFLICT, Some("holds_things"), Some("shop holds things")));
    assert!(told.lock().unwrap().is_empty());
    assert_eq!(api.call(Method::GET, &at(""), None).await.0, StatusCode::OK);
    assert_eq!(api.call_as(Some("usr_ada"), Method::DELETE, &at("?confirm=shop"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(*told.lock().unwrap(), vec![id.clone()]);
    assert_eq!(api.call(Method::GET, &at(""), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.ws.deleted(&id).unwrap().unwrap().resources.len(), 1);
    // Its members reach nothing while it's deleted (through groups neither), and its invites ended.
    assert!(api.ws.memberships_of("usr_bob").unwrap().is_empty());
    assert!(api.ws.memberships_of("usr_dan").unwrap().is_empty());
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/groups/{}", groups[1]), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.call_as(Some("usr_carol"), Method::POST, &format!("/v1/workspace/invites/{carol}/accept"), None).await.0, StatusCode::NOT_FOUND);

    // Its name taken meanwhile: not restored over another project.
    let (_, other) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    assert!(matches!(api.ws.restore(&id), Err(roll_workspace::Error::Conflict(_))));
    let (s, _) = api.call_as(Some("usr_ada"), Method::PATCH, &format!("/v1/workspace/projects/{}", other["id"].as_str().unwrap()), Some(json!({ "name": "shop-2" }))).await;
    assert_eq!(s, StatusCode::OK);
    let back = api.ws.restore(&id).unwrap();
    assert_eq!((back.name.as_str(), back.resources.len(), back.resources[0].x), ("shop", 1, 1.0));
    assert!(api.ws.deleted(&id).unwrap().is_none());
    // Back with its members and groups' roles, as they were; the deleted group's role isn't.
    let (s, p) = api.call_as(Some("usr_bob"), Method::GET, &at(""), None).await;
    assert_eq!((s, p["role"].as_str()), (StatusCode::OK, Some("developer")));
    assert_eq!(api.call_as(Some("usr_dan"), Method::GET, &at(""), None).await.1["role"], "viewer");
    let (_, roles) = api.call(Method::GET, &at("/groups"), None).await;
    assert_eq!(roles.as_array().unwrap().iter().map(|r| r["group"].as_str().unwrap()).collect::<Vec<_>>(), vec![groups[0].as_str()]);
    // Once a product purged it, it's gone for good.
    assert_eq!(api.call(Method::DELETE, &at("?confirm=shop"), None).await.0, StatusCode::NO_CONTENT);
    api.ws.forget_deleted(&id).unwrap();
    assert!(matches!(api.ws.restore(&id), Err(roll_workspace::Error::NotFound(_))));
}

/// What's put in a project while its delete still asks the products stops the delete: a bucket has no
/// home, only its place on the canvas, and would be left in no project. The next try asks about it.
#[tokio::test]
async fn what_comes_into_a_project_while_its_deleted_stops_the_delete() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = format!("/v1/workspace/projects/{id}");
    assert_eq!(api.call(Method::PUT, &format!("{at}/resources/bucket/assets"), Some(json!({ "x": 1, "y": 2 }))).await.0, StatusCode::OK);
    let (ws, comes) = (Arc::downgrade(&api.ws), std::sync::atomic::AtomicBool::new(true));
    api.ws.before_delete(Box::new(move |d| {
        if comes.swap(false, std::sync::atomic::Ordering::SeqCst) {
            ws.upgrade().unwrap().place(roll_workspace::Scope::All, &d.project.id, roll_workspace::Kind::Bucket, "uploads", 0.0, 0.0).unwrap();
        }
        Ok(())
    }));
    let (s, e) = api.call_as(Some("usr_ada"), Method::DELETE, &at, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert_eq!(api.call(Method::GET, &at, None).await.1["resources"].as_array().unwrap().len(), 2, "it's all still there");
    assert_eq!(api.call_as(Some("usr_ada"), Method::DELETE, &at, None).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_role_change_is_the_next_event_and_after_returns_only_later_ones() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "bob@example.com", "role": "developer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;

    // The project made, the maker joining, the invite sent and accepted, bob joining: the head is at 5.
    let (s, head) = api.call_as(Some("usr_ada"), Method::GET, &at("/events?latest=1"), None).await;
    assert_eq!((s, head), (StatusCode::OK, json!({ "events": [], "next": 5 })));
    for bad in ["/events?latest=1&after=1", "/events?kinds=member.nope"] {
        assert_eq!(api.call_as(Some("usr_ada"), Method::GET, &at(bad), None).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }

    let (s, _) = api.call_as(Some("usr_ada"), Method::PATCH, &at("/members/usr_bob"), Some(json!({ "role": "viewer" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, page) = api.call_as(Some("usr_ada"), Method::GET, &at("/events?after=5"), None).await;
    let e = &page["events"][0];
    assert_eq!((page["events"].as_array().unwrap().len(), &page["next"], &e["seq"], &e["kind"]), (1, &json!(6), &json!(6), &json!("member.role_changed")), "{page}");
    assert_eq!(e["data"], json!({ "user": "usr_bob", "handle": "bob", "from": { "role": "developer", "environments": null }, "to": { "role": "viewer", "environments": null }, "actor": "usr_ada" }));

    // A family, paged; a page cut short by its filter moves the cursor to the head.
    let (_, page) = api.call_as(Some("usr_ada"), Method::GET, &at("/events?kinds=member.*&limit=2"), None).await;
    let seqs = |p: &Value| p["events"].as_array().unwrap().iter().map(|e| e["seq"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!((seqs(&page), &page["next"]), (vec![2, 5], &json!(5)));
    let (_, page) = api.call_as(Some("usr_ada"), Method::GET, &at("/events?kinds=invite.*&after=4"), None).await;
    assert_eq!((seqs(&page), &page["next"]), (vec![], &json!(6)));
}

#[tokio::test]
async fn a_projects_events_are_for_whoever_sees_its_members() {
    let api = Api::new();
    let (_, p) = api.call_as(Some("usr_ada"), Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
    let (_, inv) = api.call_as(Some("usr_ada"), Method::POST, &at("/invites"), Some(json!({ "email": "bob@example.com", "role": "viewer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    api.call_as(Some("usr_bob"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;

    // Someone outside the project gets the members route's 404.
    for path in ["/members", "/events"] {
        assert_eq!(api.call_as(Some("usr_eve"), Method::GET, &at(path), None).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    // A viewer reads it, without the invite's address; its admin sees it, as in the members list.
    let sent = |page: &Value| page["events"].as_array().unwrap().iter().find(|e| e["kind"] == "invite.sent").unwrap()["data"].clone();
    let (s, page) = api.call_as(Some("usr_bob"), Method::GET, &at("/events"), None).await;
    assert_eq!((s, sent(&page).get("email")), (StatusCode::OK, None), "{page}");
    assert!(!page.to_string().contains("rlv_"), "never a token: {page}");
    let (_, page) = api.call_as(Some("usr_ada"), Method::GET, &at("/events"), None).await;
    assert_eq!(sent(&page)["email"], "bob@example.com");
}

/// roll code's side of an org, as rolld answers it: an owner `own_<name>`.
struct CodeOwners;

impl roll_workspace::OrgOwners for CodeOwners {
    fn check_name(&self, _: &str, _: bool) -> Result<(), roll_workspace::Refusal> {
        Ok(())
    }

    fn create(&self, name: &str, _: &str, _: bool) -> Result<String, roll_workspace::Refusal> {
        Ok(format!("own_{name}"))
    }

    fn rename(&self, _: &str, _: &str, _: bool) -> Result<(), roll_workspace::Refusal> {
        Ok(())
    }

    fn repos(&self, _: &str) -> Result<u64, roll_workspace::Refusal> {
        Ok(0)
    }

    fn delete(&self, _: &str) -> Result<(), roll_workspace::Refusal> {
        Ok(())
    }
}

/// An org (docs/orgs.md): anyone signed in makes one and owns it; invites by handle or email are
/// accepted by the invitee's session; an admin grants up to admin and never touches an owner; a
/// member sees the org and its members (no addresses); a member shows the org on their public
/// profile only by their own choice; the org always keeps an owner.
#[tokio::test]
async fn an_org_is_made_joined_and_left_and_always_keeps_an_owner() {
    let api = Api::new();
    api.ws.set_org_owners(Arc::new(CodeOwners));
    let (ann, bob, cat) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"));
    let (s, org) = api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "Acme" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{org}");
    let got = (org["name"].as_str(), org["role"].as_str(), org["kind"].as_str(), org["base_repo_permission"].as_str(), org["base_project_role"].as_str());
    assert_eq!(got, (Some("acme"), Some("owner"), Some("org"), Some("read"), Some("viewer")));
    assert!(org["id"].as_str().unwrap().starts_with("org_"));
    let (s, _) = api.call_as(bob, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = api.call_as(bob, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "a stranger doesn't see it");

    // By handle: listed for bob, accepted by its id, and only by him.
    let (s, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "bob", "role": "admin" }))).await;
    assert_eq!((s, inv["handle"].as_str()), (StatusCode::CREATED, Some("bob")), "{inv}");
    let (_, mine) = api.call_as(bob, Method::GET, "/v1/org-invites", None).await;
    assert_eq!(mine[0]["org_name"], "acme");
    let accept = format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap());
    let (s, _) = api.call_as(cat, Method::POST, &accept, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, m) = api.call_as(bob, Method::POST, &accept, None).await;
    assert_eq!((s, m["role"].as_str()), (StatusCode::OK, Some("admin")), "{m}");

    // Granting never reaches past the granter: an admin invites members and admins, not owners.
    let (s, _) = api.call_as(bob, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "email": "cat@example.com", "role": "owner" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, inv) = api.call_as(bob, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "email": "cat@example.com", "role": "member" }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let token = inv["url"].as_str().unwrap().split("org_invite=").nth(1).unwrap().to_string();
    let (s, _) = api.call_as(cat, Method::POST, &format!("/v1/org-invites/{token}/accept"), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = api.call_as(cat, Method::PATCH, "/v1/orgs/acme", Some(json!({ "base_repo_permission": "write" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a member changes nothing");
    // Members' own machines work on its repos until an admin keeps them to the org's own machines
    // (docs/code/agents.md): roll code reads it on every grant.
    let code_owner = org["code_owner"].as_str().unwrap().to_string();
    assert_eq!((org["member_machines"].as_bool(), api.ws.member_machines(&code_owner).unwrap()), (Some(true), Some(true)));
    let (s, _) = api.call_as(cat, Method::PATCH, "/v1/orgs/acme", Some(json!({ "member_machines": false }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, o) = api.call_as(bob, Method::PATCH, "/v1/orgs/acme", Some(json!({ "member_machines": false }))).await;
    assert_eq!((s, o["member_machines"].as_bool()), (StatusCode::OK, Some(false)), "{o}");
    assert_eq!(api.ws.member_machines(&code_owner).unwrap(), Some(false));
    let (s, _) = api.call_as(bob, Method::PATCH, "/v1/orgs/acme/members/usr_ann", Some(json!({ "role": "member" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "an admin can't demote an owner");
    let (s, _) = api.call_as(bob, Method::DELETE, "/v1/orgs/acme/members/usr_ann", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "nor remove one");
    let (s, members) = api.call_as(cat, Method::GET, "/v1/orgs/acme/members", None).await;
    assert_eq!((s, members.as_array().map(Vec::len)), (StatusCode::OK, Some(3)));
    assert!(members[0]["email"].is_null(), "only admins see addresses");

    // A membership is on nobody's public profile until its member says so, and only they say it.
    assert!(members.as_array().unwrap().iter().all(|m| m["public"] == false), "{members}");
    assert_eq!(api.ws.public_orgs("usr_cat").unwrap(), vec![]);
    let (s, _) = api.call_as(bob, Method::PATCH, "/v1/orgs/acme/members/usr_cat", Some(json!({ "public": true }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "not an admin's to set");
    let (s, _) = api.call(Method::PATCH, "/v1/orgs/acme/members/me", Some(json!({ "public": true }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "the operator isn't a member");
    let (s, _) = api.call_as(Some("usr_eve"), Method::PATCH, "/v1/orgs/acme/members/me", Some(json!({ "public": true }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "nor a stranger");
    let (s, m) = api.call_as(cat, Method::PATCH, "/v1/orgs/acme/members/me", Some(json!({ "public": true }))).await;
    assert_eq!((s, m["user"].as_str(), m["public"].as_bool()), (StatusCode::OK, Some("usr_cat"), Some(true)), "{m}");
    assert_eq!(api.ws.public_orgs("usr_cat").unwrap(), vec![("own_acme".to_string(), 3)]);
    assert_eq!(api.ws.public_orgs("usr_bob").unwrap(), vec![], "each member's own");
    // The org's page: everyone to a member, only who shows it to anyone else; the count names nobody.
    assert_eq!(api.ws.org_people("own_acme", false, 100).unwrap(), (3, vec![("usr_cat".to_string(), false)]));
    assert_eq!(api.ws.org_people("own_acme", true, 100).unwrap(), (3, vec![("usr_ann".to_string(), true), ("usr_bob".to_string(), false), ("usr_cat".to_string(), false)]));
    assert_eq!(api.ws.org_people("own_other", true, 100).unwrap(), (0, vec![]));
    let (s, m) = api.call_as(cat, Method::PATCH, "/v1/orgs/acme/members/me", Some(json!({ "public": false }))).await;
    assert_eq!((s, m["public"].as_bool()), (StatusCode::OK, Some(false)));
    assert_eq!(api.ws.public_orgs("usr_cat").unwrap(), vec![]);

    // The last owner stays until there's another.
    let (s, e) = api.call_as(ann, Method::DELETE, "/v1/orgs/acme/members/me", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("last_owner")));
    let (s, _) = api.call_as(ann, Method::PATCH, "/v1/orgs/acme/members/usr_bob", Some(json!({ "role": "owner" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = api.call_as(ann, Method::DELETE, "/v1/orgs/acme/members/me", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = api.call_as(ann, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "gone for whoever left");
    let (s, _) = api.call_as(bob, Method::DELETE, "/v1/orgs/acme/members/usr_cat", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, list) = api.call_as(cat, Method::GET, "/v1/orgs", None).await;
    assert_eq!(list, json!([]));
    // Each change is in the outbox for roll's audit log, and a removal says what was lost.
    let lost = api.ws.memberships_of("usr_cat").unwrap();
    assert!(lost.is_empty(), "{lost:?}");
}

/// SCIM groups linked to an org (docs/orgs.md, "Groups from an identity provider"): only an owner
/// in the group links one, never as `owner`; the provider's PATCH adds and removes members in its
/// write, so a person's session reaches the org on their next request and not after; a direct
/// member keeps their own role when the group drops them, and a group never lowers it.
#[tokio::test]
async fn scim_groups_linked_to_an_org_make_and_unmake_its_members() {
    use roll_workspace::GroupOp;
    let api = Api::new();
    let (ann, bob, cat, dan) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"), Some("usr_dan"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let (_, web) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": "acme" }))).await;
    let web = format!("/v1/workspace/projects/{}", web["id"].as_str().unwrap());
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "dan", "role": "admin" }))).await;
    api.call_as(dan, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    let (eng, _) = api.ws.scim_create("sso_acme", "eng", None, &["usr_ann".into(), "usr_bob".into(), "usr_dan".into()]).unwrap();
    let (ops, _) = api.ws.scim_create("sso_acme", "ops", None, &["usr_cat".into()]).unwrap();
    let link = |g: &str| format!("/v1/orgs/acme/groups/{g}");

    // Only an owner links, never as owner, and only a group they're in.
    let (s, _) = api.call_as(dan, Method::PUT, &link(&eng.id), Some(json!({ "role": "member" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "an admin doesn't link groups");
    let (s, _) = api.call_as(ann, Method::PUT, &link(&eng.id), Some(json!({ "role": "owner" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a group never makes an owner");
    let (s, _) = api.call_as(ann, Method::PUT, &link(&ops.id), Some(json!({ "role": "member" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "not a group she's in");
    let (s, l) = api.call_as(ann, Method::PUT, &link(&eng.id), Some(json!({ "role": "member" }))).await;
    assert_eq!((s, l["role"].as_str(), l["members"].as_i64()), (StatusCode::OK, Some("member"), Some(3)), "{l}");

    // bob is a member from this write on: the org and its project, on his next request.
    let (s, org) = api.call_as(bob, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!((s, org["role"].as_str()), (StatusCode::OK, Some("member")));
    assert_eq!(api.call_as(bob, Method::GET, &web, None).await.0, StatusCode::OK);
    let (_, members) = api.call_as(ann, Method::GET, "/v1/orgs/acme/members", None).await;
    let row = |who: &str| members.as_array().unwrap().iter().find(|m| m["user"] == who).cloned().unwrap();
    assert_eq!((row("usr_bob")["direct"].as_bool(), row("usr_bob")["via"][0]["name"].as_str()), (Some(false), Some("eng")), "{members}");
    assert_eq!((row("usr_ann")["role"].as_str(), row("usr_dan")["role"].as_str()), (Some("owner"), Some("admin")), "a group never lowers a direct role");
    let (s, e) = api.call_as(ann, Method::DELETE, "/v1/orgs/acme/members/usr_bob", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("managed")), "his identity provider keeps him");

    // The provider's PATCH: cat in, bob and dan out, in its own write.
    assert_eq!(api.call_as(cat, Method::GET, "/v1/orgs/acme", None).await.0, StatusCode::NOT_FOUND);
    api.ws.scim_patch("sso_acme", &eng.id, &[GroupOp::AddMembers(vec!["usr_cat".into()]), GroupOp::RemoveMembers(vec!["usr_bob".into(), "usr_dan".into()])]).unwrap();
    assert_eq!(api.call_as(cat, Method::GET, "/v1/orgs/acme", None).await.0, StatusCode::OK);
    assert_eq!(api.call_as(bob, Method::GET, "/v1/orgs/acme", None).await.0, StatusCode::NOT_FOUND, "out on his next request");
    assert_eq!(api.call_as(bob, Method::GET, &web, None).await.0, StatusCode::NOT_FOUND);
    let (s, org) = api.call_as(dan, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!((s, org["role"].as_str()), (StatusCode::OK, Some("admin")), "dan was invited: he stays as he was");

    // A link raised to admin raises cat; unlinked, cat leaves and ann stays the owner.
    api.call_as(ann, Method::PUT, &link(&eng.id), Some(json!({ "role": "admin" }))).await;
    let (_, org) = api.call_as(cat, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!(org["role"], "admin");
    let (_, linked) = api.call_as(dan, Method::GET, "/v1/orgs/acme/groups", None).await;
    assert_eq!(linked.as_array().map(|l| l.iter().map(|g| g["name"].as_str().unwrap()).collect::<Vec<_>>()), Some(vec!["eng"]));
    assert_eq!(api.call_as(ann, Method::DELETE, &link(&eng.id), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.call_as(cat, Method::GET, "/v1/orgs/acme", None).await.0, StatusCode::NOT_FOUND);
    assert!(api.ws.memberships_of("usr_cat").unwrap().is_empty());
    let (_, org) = api.call_as(ann, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!((org["role"].as_str(), org["members"].as_i64()), (Some("owner"), Some(2)));
}

/// An org's projects (docs/orgs.md): its owners and admins make them, members have the base role
/// (a change counts on the next request), a project moves in only for an admin of both, a rename
/// redirects, and an org is deleted only when it's empty.
#[tokio::test]
async fn an_orgs_projects_follow_its_roles_base_transfers_and_renames() {
    let api = Api::new();
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    let (_, org) = api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let org_id = org["id"].as_str().unwrap().to_string();
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "bob", "role": "member" }))).await;
    api.call_as(bob, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;

    let (s, _) = api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": "acme" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a member makes no projects in the org");
    let (s, web) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": "acme" }))).await;
    assert_eq!((s, web["owner"].as_str(), web["role"].as_str()), (StatusCode::CREATED, Some(org_id.as_str()), Some("owner")), "{web}");
    // In front of a person, a token or a bot's turn (making allowed, administering asked) makes a
    // project where the person's org role may: ann's, not bob's.
    let by_turn = |user: &str, name: &str| {
        let mut req = Request::builder().method(Method::POST).uri("/v1/workspace/projects").header("content-type", "application/json").body(Body::from(json!({ "name": name, "org": "acme" }).to_string())).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: user.into(), handle: user.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_test".into() });
        let rules = serde_json::from_value(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow", "admin": "ask", "delete": "ask" } }])).unwrap();
        req.extensions_mut().insert(roll_auth::Grant { id: "tok_turn".into(), name: "bot @rev · btn_1".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules), user: Some(user.into()), ask_otherwise: false, consented: false });
        let session = roll_auth::roles::session_scope(&api.ws.memberships_of(user).unwrap());
        req.extensions_mut().insert(roll_auth::SessionGrant(roll_auth::Grant { id: "ses_test".into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(session), user: Some(user.into()), ask_otherwise: false, consented: false }));
        api.router.clone().oneshot(req)
    };
    assert_eq!(by_turn("usr_ann", "docs").await.unwrap().status(), StatusCode::CREATED, "ann's bot makes one where she may");
    assert_eq!(by_turn("usr_bob", "docs2").await.unwrap().status(), StatusCode::FORBIDDEN, "bob's never: he's a member");
    let docs = api.call_as(ann, Method::GET, "/v1/workspace/projects", None).await.1.as_array().unwrap().iter().find(|p| p["name"] == "docs").unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(api.call_as(ann, Method::DELETE, &format!("/v1/workspace/projects/{docs}"), None).await.0, StatusCode::NO_CONTENT);
    let web = web["id"].as_str().unwrap().to_string();
    let (_, list) = api.call_as(bob, Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!((names(&list), list[0]["role"].as_str()), (vec!["web"], Some("viewer")));

    // The base role, read on every request.
    let (s, _) = api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "base_project_role": "none" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = api.call_as(bob, Method::GET, &format!("/v1/workspace/projects/{web}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "base_project_role": "developer" }))).await;
    let (_, p) = api.call_as(bob, Method::GET, &format!("/v1/workspace/projects/{web}"), None).await;
    assert_eq!(p["role"], "developer");

    // Transfer: an admin of the project and of the org.
    let (_, api_p) = api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "api" }))).await;
    let transfer = format!("/v1/workspace/projects/{}/transfer", api_p["id"].as_str().unwrap());
    let (s, _) = api.call_as(bob, Method::POST, &transfer, Some(json!({ "org": "acme" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "not an org admin yet");
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme/members/usr_bob", Some(json!({ "role": "admin" }))).await;
    let (s, moved) = api.call_as(bob, Method::POST, &transfer, Some(json!({ "org": "acme" }))).await;
    assert_eq!((s, moved["owner"].as_str()), (StatusCode::OK, Some(org_id.as_str())), "{moved}");
    let (_, p) = api.call_as(ann, Method::GET, &format!("/v1/workspace/projects/{}", api_p["id"].as_str().unwrap()), None).await;
    assert_eq!(p["role"], "owner", "the org's owners own its projects");
    let (_, other) = api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    let (s, _) = api.call_as(bob, Method::POST, &format!("/v1/workspace/projects/{}/transfer", other["id"].as_str().unwrap()), Some(json!({ "org": "acme" }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "the org has a web already");

    // A rename: the old name redirects to who sees the org.
    let (s, o) = api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "name": "acme-inc" }))).await;
    assert_eq!((s, o["name"].as_str()), (StatusCode::OK, Some("acme-inc")));
    let (s, r) = api.call_as(bob, Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!((s, r["redirect"].as_str()), (StatusCode::MOVED_PERMANENTLY, Some("acme-inc")));
    let (s, _) = api.call_as(Some("usr_cat"), Method::GET, "/v1/orgs/acme", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, e) = api.call_as(ann, Method::DELETE, "/v1/orgs/acme-inc", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("not_empty")));
    let (s, _) = api.call_as(bob, Method::DELETE, "/v1/orgs/acme-inc", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only an owner deletes it");
}

/// Org names (docs/orgs.md, "Names"): five new ones at once and no more until later, whoever asks
/// by making an org or renaming one; a name given up is still its org's, and whoever deleted it's.
#[tokio::test]
async fn org_names_are_taken_at_a_pace_and_a_name_given_up_is_kept() {
    let api = Api::new();
    api.ws.set_org_owners(Arc::new(CodeOwners));
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    let make = async |who, name: &str| api.call_as(who, Method::POST, "/v1/orgs", Some(json!({ "name": name }))).await;
    assert_eq!(make(ann, "acme").await.0, StatusCode::CREATED);
    let (s, _) = api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "name": "acme-inc" }))).await;
    assert_eq!(s, StatusCode::OK);
    // Nobody else gets it, and it says for how long; ann takes it back, for a new org too.
    let (s, e) = make(bob, "acme").await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("taken")), "{e}");
    assert!(e["error"].as_str().unwrap().ends_with("free again in 90 days"), "{e}");
    assert!(api.ws.name_kept("Acme", None).unwrap().is_some(), "nor as a handle");
    assert_eq!(api.ws.name_kept("acme", Some("usr_ann")).unwrap(), None);
    assert_eq!(make(ann, "acme").await.0, StatusCode::CREATED);
    // Deleted, it's whoever deleted it's.
    assert_eq!(api.call_as(ann, Method::DELETE, "/v1/orgs/acme", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(make(bob, "acme").await.0, StatusCode::CONFLICT);
    assert_eq!(make(ann, "acme").await.0, StatusCode::CREATED);
    // Two new names so far (taking one back is none): three more, then it waits, a rename too.
    for name in ["mars", "moon", "venus"] {
        assert_eq!(make(ann, name).await.0, StatusCode::CREATED, "{name}");
    }
    let (s, e) = make(ann, "pluto").await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("too_fast")), "{e}");
    let (s, e) = api.call_as(ann, Method::PATCH, "/v1/orgs/mars", Some(json!({ "name": "pluto" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("too_fast")), "{e}");
    assert_eq!(make(bob, "pluto").await.0, StatusCode::CREATED, "each person's own");
}

/// A well-known name (docs/orgs.md, "Names") is whoever's has the record at its domain: the
/// person's who asked for that record, and nobody else's.
#[tokio::test]
async fn a_well_known_name_takes_a_record_at_its_domain() {
    let api = Api::new();
    api.ws.set_org_owners(Arc::new(CodeOwners));
    let dns: Arc<std::sync::Mutex<Option<(String, String)>>> = Arc::default();
    let at = dns.clone();
    api.ws.set_txt_lookup(Arc::new(move |host| {
        let there = at.lock().unwrap().clone().filter(|(n, _)| *n == host).map(|(_, v)| v);
        Box::pin(async move { there.into_iter().collect() })
    }));
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    let make = async |who| api.call_as(who, Method::POST, "/v1/orgs", Some(json!({ "name": "stripe" }))).await;
    let prove = async |who, name: &str| api.call_as(who, Method::POST, &format!("/v1/org-names/{name}/proof"), None).await;
    let (s, e) = make(ann).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("kept_for")), "{e}");
    assert_eq!(prove(ann, "acme").await.0, StatusCode::NOT_FOUND, "anybody's");
    let (s, p) = prove(ann, "stripe").await;
    assert_eq!((s, p["domain"].as_str(), p["dns"]["name"].as_str(), p["proved"].as_bool()), (StatusCode::OK, Some("stripe.com"), Some("_roll-name.stripe.com"), Some(false)), "{p}");
    *dns.lock().unwrap() = Some(("_roll-name.stripe.com".into(), p["dns"]["value"].as_str().unwrap().into()));
    let (_, now) = prove(ann, "stripe").await;
    assert_eq!((&now["dns"], now["proved"].as_bool()), (&p["dns"], Some(true)), "{now}");
    // bob asked for a record of his own, which isn't there.
    prove(bob, "stripe").await;
    assert_eq!(prove(bob, "stripe").await.1["proved"], false);
    assert_eq!(make(bob).await.0, StatusCode::CONFLICT);
    assert_eq!(make(ann).await.0, StatusCode::CREATED);
}

type Told = Vec<(String, roll_workspace::unused::NameNews)>;

/// What a test says is in an org, and what its owners were told.
#[derive(Default)]
struct Uses(std::sync::Mutex<(std::collections::HashSet<String>, Told)>);

impl roll_workspace::unused::OrgUse for Uses {
    fn in_use(&self, id: &str, _: Option<&str>) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().0.contains(id))
    }
    fn tell(&self, _: &str, name: &str, news: roll_workspace::unused::NameNews) -> Result<(), String> {
        self.0.lock().unwrap().1.push((name.into(), news));
        Ok(())
    }
}

/// An org with nothing in it for 30 days has its owners told, and 14 days later its name is
/// anybody's and it has another; one with something in it, then or before, keeps its name.
#[tokio::test]
async fn an_unused_orgs_name_comes_free_after_its_owners_are_told() {
    use roll_workspace::unused::NameNews;
    const DAY: i64 = 24 * 3_600_000;
    let api = Api::new();
    api.ws.set_org_owners(Arc::new(CodeOwners));
    let uses = Arc::new(Uses::default());
    api.ws.set_org_use(uses.clone());
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    let mut ids = std::collections::HashMap::new();
    for name in ["empty", "coded", "late", "canvas", "team"] {
        let (s, o) = api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": name }))).await;
        assert_eq!(s, StatusCode::CREATED);
        ids.insert(name, o["id"].as_str().unwrap().to_string());
    }
    uses.0.lock().unwrap().0.insert(ids["coded"].clone());
    let (_, p) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": ids["canvas"] }))).await;
    let (s, _) = api.call(Method::PUT, &format!("/v1/workspace/projects/{}/resources/redis/rdb_1", p["id"].as_str().unwrap()), Some(json!({ "x": 0, "y": 0 }))).await;
    assert!(s.is_success(), "{s}");
    // One shared with a team of two is theirs to work on; with an org of one, it keeps nothing.
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/team/invites", Some(json!({ "handle": "bob", "role": "member" }))).await;
    api.call_as(bob, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    let (_, own) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "app" }))).await;
    let own = format!("/v1/workspace/projects/{}", own["id"].as_str().unwrap());
    api.call(Method::PUT, &format!("{own}/resources/redis/rdb_2"), Some(json!({ "x": 0, "y": 0 }))).await;
    for org in ["team", "empty"] {
        assert_eq!(api.call_as(ann, Method::PUT, &format!("{own}/orgs/{org}"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
    }
    let start = api.call_as(ann, Method::GET, "/v1/orgs/empty", None).await.1["created_at"].as_i64().unwrap() + 60_000;
    let at = |days: i64| start + days * DAY;
    let told = || std::mem::take(&mut uses.0.lock().unwrap().1);

    assert_eq!(api.ws.sweep_unused_orgs(at(29)).unwrap(), 0);
    assert_eq!(told(), []);
    assert_eq!(api.ws.sweep_unused_orgs(at(30)).unwrap(), 0);
    let mut heard = told();
    heard.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(heard, [("empty".to_string(), NameNews::FreeAt(at(44))), ("late".into(), NameNews::FreeAt(at(44)))]);
    assert_eq!(api.call_as(ann, Method::GET, "/v1/orgs/late", None).await.1["name_free_at"], at(44));

    // Something is in one of them in time.
    uses.0.lock().unwrap().0.insert(ids["late"].clone());
    assert_eq!(api.ws.sweep_unused_orgs(at(43)).unwrap(), 0);
    assert!(told().contains(&("late".into(), NameNews::Kept)));
    assert_eq!(api.ws.sweep_unused_orgs(at(44)).unwrap(), 1);
    assert_eq!(told(), [("empty".to_string(), NameNews::Free)]);
    let (_, org) = api.call_as(ann, Method::GET, &format!("/v1/orgs/{}", ids["empty"]), None).await;
    assert!(org["name"].as_str().unwrap().starts_with("org-") && org["name_free_at"].is_null(), "{org}");
    for name in ["coded", "late", "canvas", "team"] {
        assert_eq!(api.call_as(ann, Method::GET, &format!("/v1/orgs/{name}"), None).await.0, StatusCode::OK, "{name}");
    }
    assert_eq!(api.call_as(bob, Method::POST, "/v1/orgs", Some(json!({ "name": "empty" }))).await.0, StatusCode::CREATED);

    // One that was used has as long again once it's empty, and its name is kept for its owners then.
    uses.0.lock().unwrap().0.remove(&ids["late"]);
    for day in [50, 79] {
        api.ws.sweep_unused_orgs(at(day)).unwrap();
    }
    assert!(!told().iter().any(|t| t.0 == "late"));
    for (day, freed) in [(80, 0), (94, 1)] {
        api.ws.sweep_unused_orgs(at(day)).unwrap();
        let (_, org) = api.call_as(ann, Method::GET, &format!("/v1/orgs/{}", ids["late"]), None).await;
        assert_eq!(i64::from(org["name"] != "late"), freed, "{day}: {org}");
    }
    assert_eq!(api.call_as(bob, Method::POST, "/v1/orgs", Some(json!({ "name": "late" }))).await.0, StatusCode::CONFLICT);
}

/// Resending an org invite (docs/orgs.md, "Invite and accept"): a fresh link for the same person
/// and role, the old one dead at once; only someone who may give its role resends it.
#[tokio::test]
async fn an_org_invite_is_resent_with_a_fresh_link_and_the_old_one_stops() {
    let api = Api::new();
    let (ann, bob, cat) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "bob", "role": "admin" }))).await;
    api.call_as(bob, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    let (s, owner_inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "email": "dan@example.com", "role": "owner" }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, cat_inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "email": "cat@example.com", "role": "member" }))).await;
    let old_token = cat_inv["url"].as_str().unwrap().split("org_invite=").nth(1).unwrap().to_string();

    let resend = |i: &Value| format!("/v1/orgs/acme/invites/{}/resend", i["id"].as_str().unwrap());
    let (s, _) = api.call_as(bob, Method::POST, &resend(&owner_inv), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "an admin can't resend an owner's invite");
    let (s, again) = api.call_as(bob, Method::POST, &resend(&cat_inv), None).await;
    assert_eq!((s, again["email"].as_str(), again["role"].as_str()), (StatusCode::CREATED, Some("cat@example.com"), Some("member")), "{again}");
    assert_ne!(again["id"], cat_inv["id"]);
    let (_, pending) = api.call_as(ann, Method::GET, "/v1/orgs/acme/invites", None).await;
    let ids: Vec<&str> = pending.as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&again["id"].as_str().unwrap()) && !ids.contains(&cat_inv["id"].as_str().unwrap()), "{pending}");
    let (s, _) = api.call_as(bob, Method::POST, &resend(&cat_inv), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "the old one is gone");

    let (s, _) = api.call_as(cat, Method::POST, &format!("/v1/org-invites/{old_token}/accept"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "the old link stopped working");
    let token = again["url"].as_str().unwrap().split("org_invite=").nth(1).unwrap().to_string();
    let (s, m) = api.call_as(cat, Method::POST, &format!("/v1/org-invites/{token}/accept"), None).await;
    assert_eq!((s, m["role"].as_str()), (StatusCode::OK, Some("member")), "{m}");
}

/// Taken out of a project or an org, nobody comes back by an invite that was still open, whatever role
/// it gives, also when their account was disabled at the time. One made afterwards works.
#[tokio::test]
async fn who_is_taken_out_doesnt_come_back_by_an_open_invite() {
    let bob_disabled = Arc::new(BobDisabled::default());
    let api = Api::with(bob_disabled.clone());
    let (ann, bob, cat) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"));
    let disable = |on: bool| bob_disabled.0.store(on, std::sync::atomic::Ordering::SeqCst);
    let out = async |path: String| assert_eq!(api.call_as(cat, Method::DELETE, &path, None).await.0, StatusCode::NO_CONTENT, "{path}");

    let (_, p) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let shop = format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap());
    let invite = async |who: &str, role: &str| {
        let (s, i) = api.call_as(ann, Method::POST, &format!("{shop}/invites"), Some(json!({ "email": format!("{who}@example.com"), "role": role }))).await;
        assert_eq!(s, StatusCode::CREATED, "{i}");
        i["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string()
    };
    let accept = async |who, token: String| api.call_as(who, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0;
    assert_eq!(accept(cat, invite("cat", "admin").await).await, StatusCode::OK);
    assert_eq!(accept(bob, invite("bob", "developer").await).await, StatusCode::OK);
    // More than cat, an admin, may give or revoke.
    let open = invite("bob", "owner").await;
    out(format!("{shop}/members/usr_bob")).await;
    assert_eq!(accept(bob, open).await, StatusCode::NOT_FOUND);
    assert_eq!(accept(bob, invite("bob", "developer").await).await, StatusCode::OK, "one made afterwards");
    let open = invite("bob", "developer").await;
    disable(true);
    out(format!("{shop}/members/usr_bob")).await;
    disable(false);
    assert_eq!(accept(bob, open).await, StatusCode::NOT_FOUND, "disabled while taken out");

    // An org's invites name an address or a person: one of each can be open.
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let invite = async |to: Value| {
        let (s, i) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(to)).await;
        assert_eq!(s, StatusCode::CREATED, "{i}");
        i["id"].as_str().unwrap().to_string()
    };
    let accept = async |who, id: String| api.call_as(who, Method::POST, &format!("/v1/org-invites/{id}/accept"), None).await.0;
    assert_eq!(accept(cat, invite(json!({ "handle": "cat", "role": "admin" })).await).await, StatusCode::OK);
    let by_handle = invite(json!({ "handle": "bob", "role": "member" })).await;
    assert_eq!(accept(bob, invite(json!({ "email": "bob@example.com", "role": "member" })).await).await, StatusCode::OK);
    let by_address = invite(json!({ "email": "bob@example.com", "role": "owner" })).await;
    out("/v1/orgs/acme/members/usr_bob".into()).await;
    assert_eq!((accept(bob, by_handle).await, accept(bob, by_address).await), (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
    assert_eq!(accept(bob, invite(json!({ "handle": "bob", "role": "member" })).await).await, StatusCode::OK, "one made afterwards");
}

/// Somebody whose role was lowered doesn't get the old one back by an older invite: not as a member, and
/// not by leaving first. In a project and in an org.
#[tokio::test]
async fn an_older_invite_gives_no_role_back_that_was_lowered() {
    let api = Api::new();
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    let (_, p) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    for (at, answer, param, lower) in [
        (format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap()), "/v1/workspace/invites", "token=", "viewer"),
        ("/v1/orgs/acme".into(), "/v1/org-invites", "org_invite=", "member"),
    ] {
        let invite = async || {
            let (s, i) = api.call_as(ann, Method::POST, &format!("{at}/invites"), Some(json!({ "email": "bob@example.com", "role": "admin" }))).await;
            assert_eq!(s, StatusCode::CREATED, "{i}");
            i["url"].as_str().unwrap().split(param).nth(1).unwrap().to_string()
        };
        let accept = async |token: String| api.call_as(bob, Method::POST, &format!("{answer}/{token}/accept"), None).await.0;
        assert_eq!(accept(invite().await).await, StatusCode::OK, "{at}");
        let older = invite().await;
        let (s, m) = api.call_as(ann, Method::PATCH, &format!("{at}/members/usr_bob"), Some(json!({ "role": lower }))).await;
        assert_eq!((s, m["role"].as_str()), (StatusCode::OK, Some(lower)), "{m}");

        assert_eq!(accept(older.clone()).await, StatusCode::CONFLICT, "{at}: still a member");
        let (_, members) = api.call_as(ann, Method::GET, &format!("{at}/members"), None).await;
        assert_eq!(members.as_array().unwrap().iter().find(|m| m["user"] == "usr_bob").unwrap()["role"], lower, "{members}");

        assert_eq!(api.call_as(bob, Method::DELETE, &format!("{at}/members/me"), None).await.0, StatusCode::NO_CONTENT, "{at}");
        assert_eq!(accept(older).await, StatusCode::NOT_FOUND, "{at}: left, and not back by it");
        assert_eq!(accept(invite().await).await, StatusCode::OK, "{at}: a new one works");
    }
}

/// An invite from before somebody left brings them back by no way: here it's to an address their
/// account didn't have while they left, so leaving couldn't end it. In a project and in an org.
#[tokio::test]
async fn an_invite_from_before_somebody_left_doesnt_bring_them_back() {
    let bob_moves = Arc::new(BobMoves::default());
    let api = Api::with(bob_moves.clone());
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    let (_, p) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    for (at, answer, param) in [
        (format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap()), "/v1/workspace/invites", "token="),
        ("/v1/orgs/acme".into(), "/v1/org-invites", "org_invite="),
    ] {
        let invite = async || {
            let (s, i) = api.call_as(ann, Method::POST, &format!("{at}/invites"), Some(json!({ "email": "bob@example.com", "role": "admin" }))).await;
            assert_eq!(s, StatusCode::CREATED, "{i}");
            i["url"].as_str().unwrap().split(param).nth(1).unwrap().to_string()
        };
        let accept = async |token: String| api.call_as(bob, Method::POST, &format!("{answer}/{token}/accept"), None).await.0;
        let waiting = async || api.call_as(bob, Method::GET, answer, None).await.1.as_array().unwrap().len();
        assert_eq!(accept(invite().await).await, StatusCode::OK, "{at}");
        let older = invite().await;
        assert_eq!(waiting().await, 1, "{at}");
        // Times are in milliseconds, and leaving is later than the invite.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        bob_moves.0.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(api.call_as(bob, Method::DELETE, &format!("{at}/members/me"), None).await.0, StatusCode::NO_CONTENT, "{at}");
        bob_moves.0.store(false, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(waiting().await, 0, "{at}: nothing to press that would fail");
        assert_eq!(accept(older).await, StatusCode::NOT_FOUND, "{at}");
        let new = invite().await;
        assert_eq!(waiting().await, 1, "{at}: a new one");
        assert_eq!(accept(new).await, StatusCode::OK, "{at}: a new one");
    }
}

/// Moving a project out of an org (docs/orgs.md, "Transfer"): to the org owner or admin asking,
/// who owns it from then on; the org's members keep only what they were given on it.
#[tokio::test]
async fn a_project_moves_out_of_an_org_to_the_admin_who_takes_it() {
    let api = Api::new();
    let (ann, bob, cat) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    for (handle, role) in [("bob", "admin"), ("cat", "member")] {
        let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": handle, "role": role }))).await;
        api.call_as(Some(&*format!("usr_{handle}")), Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    }
    let (_, web) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": "acme" }))).await;
    let web = web["id"].as_str().unwrap().to_string();
    let out = format!("/v1/workspace/projects/{web}/transfer");

    let (s, _) = api.call_as(cat, Method::POST, &out, Some(json!({ "to": "me" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a member doesn't take the org's projects");
    let (s, _) = api.call_as(bob, Method::POST, &out, Some(json!({ "to": "someone" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, mine) = api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    let (s, _) = api.call_as(bob, Method::POST, &out, Some(json!({ "to": "me" }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "bob has a web already");
    api.call_as(bob, Method::DELETE, &format!("/v1/workspace/projects/{}", mine["id"].as_str().unwrap()), None).await;

    let (s, moved) = api.call_as(bob, Method::POST, &out, Some(json!({ "to": "me" }))).await;
    assert_eq!((s, moved["owner"].as_str(), moved["role"].as_str()), (StatusCode::OK, Some("usr_bob"), Some("owner")), "{moved}");
    let (s, _) = api.call_as(cat, Method::GET, &format!("/v1/workspace/projects/{web}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "the org's base role went with the org");
    let (s, _) = api.call_as(ann, Method::GET, &format!("/v1/workspace/projects/{web}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "so did its owners'");
    let (s, _) = api.call_as(bob, Method::POST, &out, Some(json!({ "to": "me" }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "it isn't in an org any more");
    // And back in, as before.
    let (s, back) = api.call_as(bob, Method::POST, &out, Some(json!({ "org": "acme" }))).await;
    assert_eq!((s, back["owner"].as_str().map(|o| o.starts_with("org_"))), (StatusCode::OK, Some(true)), "{back}");
}

/// A project leaves its owner only by who may take it from them (docs/orgs.md, "Transfer"): its
/// admin who runs an org of their own can't move an org's project, another person's or the
/// operator's there, whatever token is in front of them; and the org it leaves for another org
/// hears where it went, its people keeping only what they hold on the project itself.
#[tokio::test]
async fn a_projects_admin_never_moves_it_from_under_its_owner() {
    let api = Api::new();
    let events = Arc::new(std::sync::Mutex::new(Vec::<(String, String, Option<String>, Value)>::new()));
    let seen = events.clone();
    api.ws.on_event(Box::new(move |e| {
        seen.lock().unwrap().push((e.action.clone(), e.project.clone(), e.subject.clone(), e.detail.clone()));
        Ok(())
    }));
    let (ann, bob, cat, dan) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"), Some("usr_dan"));
    let (_, acme) = api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let acme = acme["id"].as_str().unwrap().to_string();
    for who in ["cat", "dan"] {
        let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": who, "role": "member" }))).await;
        api.call_as(Some(&*format!("usr_{who}")), Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    }
    api.call_as(cat, Method::POST, "/v1/orgs", Some(json!({ "name": "cats" }))).await;
    // Cat is an admin of three projects: the org's (where they're a plain member), bob's own and
    // the operator's.
    let mut ids = Vec::new();
    for (owner, name, org) in [(ann, "web", Some("acme")), (bob, "api", None), (None, "ops", None)] {
        let mut body = json!({ "name": name });
        if let Some(o) = org {
            body["org"] = json!(o);
        }
        let (s, p) = api.call_as(owner, Method::POST, "/v1/workspace/projects", Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{p}");
        let id = p["id"].as_str().unwrap().to_string();
        let (s, inv) = api.call_as(owner, Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": "cat@example.com", "role": "admin" }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(api.call_as(cat, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
        assert_eq!(api.call_as(cat, Method::GET, &format!("/v1/workspace/projects/{id}"), None).await.1["role"], "admin");
        ids.push((id, p["owner"].clone()));
    }
    let to = |id: &str| format!("/v1/workspace/projects/{id}/transfer");
    let mut got = Vec::new();
    for (id, _) in &ids {
        got.push(api.call_as(cat, Method::POST, &to(id), Some(json!({ "org": "cats" }))).await.0);
    }
    assert_eq!(got, [StatusCode::FORBIDDEN; 3], "the org's, bob's, the operator's");
    // The same answer for what's in one of them (a service offered to another owner).
    let person = |id: &str| roll_workspace::Actor { id: id.into(), user: Some(id.into()), ..Default::default() };
    for (id, _) in &ids {
        assert!(matches!(api.ws.may_leave(&person("usr_cat"), id), Err(roll_workspace::Error::Forbidden(_))));
        assert!(api.ws.may_leave(&roll_workspace::Actor::operator(), id).is_ok());
    }
    assert!(api.ws.may_leave(&person("usr_ann"), &ids[0].0).is_ok(), "the org's owner");
    assert!(matches!(api.ws.may_leave(&person("usr_dan"), &ids[1].0), Err(roll_workspace::Error::NotFound(_))), "a project they don't see");
    // A token with every right on the workspace in front of cat adds none, and one of the
    // operator's isn't the operator.
    let by_token = |person: Option<&str>, id: &str| {
        let mut req = api.signed(person, Request::builder().method(Method::POST).uri(to(id)).header("content-type", "application/json").body(Body::from(json!({ "org": "cats" }).to_string())).unwrap());
        let rules = serde_json::from_value(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow", "admin": "allow", "delete": "allow" } }])).unwrap();
        if let Some(session) = req.extensions_mut().remove::<roll_auth::Grant>() {
            req.extensions_mut().insert(roll_auth::SessionGrant(session));
        }
        req.extensions_mut().insert(roll_auth::Grant { id: "tok_1".into(), name: "all".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules), user: person.map(Arc::from), ask_otherwise: false, consented: false });
        api.router.clone().oneshot(req)
    };
    for (id, _) in &ids {
        assert_eq!(by_token(cat, id).await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    for (id, _) in &ids[1..] {
        assert_eq!(by_token(None, id).await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    for (id, owner) in &ids {
        assert_eq!(&api.call(Method::GET, &format!("/v1/workspace/projects/{id}"), None).await.1["owner"], owner, "nothing moved");
    }
    assert!(!events.lock().unwrap().iter().any(|(a, ..)| a == "project.transfer"));

    // Ann runs both orgs: acme's own row says where it went, dan loses it with acme, and cat
    // keeps the role they hold on the project.
    let (_, beta) = api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "beta" }))).await;
    let web = ids[0].0.clone();
    let get = format!("/v1/workspace/projects/{web}");
    assert_eq!(api.call_as(dan, Method::GET, &get, None).await.0, StatusCode::OK);
    let (s, moved) = api.call_as(ann, Method::POST, &to(&web), Some(json!({ "org": "beta" }))).await;
    assert_eq!((s, &moved["owner"]), (StatusCode::OK, &beta["id"]), "{moved}");
    assert_eq!(api.call_as(dan, Method::GET, &get, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.call_as(cat, Method::GET, &get, None).await.1["role"], "admin");
    let events = events.lock().unwrap();
    assert!(events.contains(&("org.project_left".into(), acme.clone(), None, json!({ "project": web, "to": beta["id"] }))), "{events:?}");
    let lost: Vec<&str> = events.iter().filter(|(a, p, ..)| a == "org.lost" && *p == acme).filter_map(|(_, _, s, _)| s.as_deref()).collect();
    assert!(lost.contains(&"usr_dan") && lost.contains(&"usr_cat"), "what they held through acme is looked at again: {lost:?}");
}

/// A person's shortcuts to what lives in their orgs (docs/workspace.md, "Shortcuts"): only to
/// something in an org they reach, read back with the org it lives in, only while they still reach
/// it, never with a token, and dropped when they leave the org.
#[tokio::test]
async fn shortcuts_reach_only_whats_in_your_orgs_and_go_when_you_leave() {
    let api = Api::new();
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme", "display_name": "Acme" }))).await;
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "bob", "role": "member" }))).await;
    api.call_as(bob, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    let (_, web) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": "acme" }))).await;
    let web = web["id"].as_str().unwrap().to_string();
    let (s, _) = api.call_as(ann, Method::PUT, &format!("/v1/workspace/projects/{web}/resources/repo/acme%2Fsite"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, own) = api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "notes" }))).await;

    let (s, _) = api.call_as(bob, Method::PUT, &format!("/v1/workspace/shortcuts/project/{}", own["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "their own project is in their view already");
    let (s, _) = api.call_as(bob, Method::PUT, "/v1/workspace/shortcuts/project/prj_nothing", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, pinned) = api.call_as(bob, Method::PUT, &format!("/v1/workspace/shortcuts/project/{web}"), None).await;
    assert_eq!((s, pinned["org"]["name"].as_str(), pinned["project"].as_str()), (StatusCode::OK, Some("acme"), Some(&*web)), "{pinned}");
    let (s, _) = api.call_as(bob, Method::PUT, "/v1/workspace/shortcuts/repo/acme%2Fsite", None).await;
    assert_eq!(s, StatusCode::OK);
    // The whole org, by its id, while they're in it: it's on no project.
    let org = pinned["org"]["id"].as_str().unwrap().to_string();
    let whole = format!("/v1/workspace/shortcuts/org/{org}");
    assert_eq!(api.call_as(Some("usr_carol"), Method::PUT, &whole, None).await.0, StatusCode::NOT_FOUND, "not an org carol is in");
    let (s, all) = api.call_as(bob, Method::PUT, &whole, None).await;
    assert_eq!((s, all["org"]["name"].as_str(), all["project"].is_null()), (StatusCode::OK, Some("acme"), true), "{all}");
    let (_, list) = api.call_as(bob, Method::GET, "/v1/workspace/shortcuts", None).await;
    let got: Vec<(&str, &str, &str)> = list.as_array().unwrap().iter().map(|x| (x["kind"].as_str().unwrap(), x["ref"].as_str().unwrap(), x["org"]["display_name"].as_str().unwrap())).collect();
    assert_eq!(got.len(), 3, "{list}");
    assert!(got.contains(&("org", &*org, "Acme")) && got.contains(&("project", &*web, "Acme")) && got.contains(&("repo", "acme/site", "Acme")), "{list}");

    // A token never reads or keeps them: they're the person's own.
    let mut req = Request::builder().method(Method::GET).uri("/v1/workspace/shortcuts").body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_bob".into(), handle: "bob".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_test".into() });
    req.extensions_mut().insert(roll_auth::Grant { id: "tok_1".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(Default::default()), user: Some("usr_bob".into()), ask_otherwise: false, consented: false });
    assert_eq!(api.router.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);

    // Checked on every read: a base role of none takes the org's projects away from a member.
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "base_project_role": "none" }))).await;
    let (_, list) = api.call_as(bob, Method::GET, "/v1/workspace/shortcuts", None).await;
    let kinds: Vec<&str> = list.as_array().unwrap().iter().map(|x| x["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["org"], "nothing bob doesn't reach: still in the org, with nothing of it to see");
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme", Some(json!({ "base_project_role": "viewer" }))).await;
    let (_, list) = api.call_as(bob, Method::GET, "/v1/workspace/shortcuts", None).await;
    assert_eq!(list.as_array().unwrap().len(), 3, "back as they reach it again");

    // Leaving drops them for good: joining again doesn't bring them back.
    let (s, _) = api.call_as(bob, Method::DELETE, "/v1/orgs/acme/members/me", None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": "bob", "role": "member" }))).await;
    api.call_as(bob, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
    let (_, list) = api.call_as(bob, Method::GET, "/v1/workspace/shortcuts", None).await;
    assert_eq!(list, json!([]));
}

/// Someone invited to one of an org's projects, not to the org, is told whose it is; a person's own
/// project names no org.
#[tokio::test]
async fn a_guest_in_an_orgs_project_sees_which_org_its_in() {
    let api = Api::new();
    let (ann, bob) = (Some("usr_ann"), Some("usr_bob"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme", "display_name": "Acme" }))).await;
    let (_, web) = api.call_as(ann, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web", "org": "acme" }))).await;
    let web = web["id"].as_str().unwrap().to_string();
    let (_, inv) = api.call_as(ann, Method::POST, &format!("/v1/workspace/projects/{web}/invites"), Some(json!({ "email": "bob@example.com", "role": "developer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap();
    api.call_as(bob, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "notes" }))).await;

    let (_, mine) = api.call_as(bob, Method::GET, "/v1/orgs", None).await;
    assert_eq!(mine, json!([]), "bob isn't in the org");
    let (_, list) = api.call_as(bob, Method::GET, "/v1/workspace/projects", None).await;
    let of = |name: &str| list.as_array().unwrap().iter().find(|p| p["name"] == name).unwrap_or_else(|| panic!("{list}"))["org"].clone();
    assert_eq!((of("web")["name"].as_str(), of("web")["display_name"].as_str(), of("notes")), (Some("acme"), Some("Acme"), Value::Null));
    let (_, one) = api.call_as(bob, Method::GET, &format!("/v1/workspace/projects/{web}"), None).await;
    assert_eq!(one["org"], of("web"));
}

/// A project shared with an org (docs/orgs.md, "Sharing a project"): its people are in while they're
/// in the org and it's shared, whoever joins later too, and it stays its owner's.
#[tokio::test]
async fn a_project_shared_with_an_org_is_open_to_its_people_while_it_is() {
    let api = Api::new();
    let (ann, bob, cat, dan) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"), Some("usr_dan"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme", "display_name": "Acme" }))).await;
    let join = async |who: &str, role: &str| {
        let (_, inv) = api.call_as(ann, Method::POST, "/v1/orgs/acme/invites", Some(json!({ "handle": who, "role": role }))).await;
        let (s, m) = api.call_as(Some(&format!("usr_{who}")), Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
        assert_eq!(s, StatusCode::OK, "{m}");
    };
    join("bob", "member").await;
    join("dan", "admin").await;
    let (_, p) = api.call_as(bob, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (at, share) = (format!("/v1/workspace/projects/{id}"), format!("/v1/workspace/projects/{id}/orgs/acme"));
    let sees = async |who: Option<&str>| api.call_as(who, Method::GET, &at, None).await;

    // Only its admin shares it, in an org they're in, and never as its owner.
    assert_eq!(api.call_as(ann, Method::PUT, &share, Some(json!({ "role": "viewer" }))).await.0, StatusCode::NOT_FOUND);
    let (_, notes) = api.call_as(cat, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "notes" }))).await;
    let (s, _) = api.call_as(cat, Method::PUT, &format!("/v1/workspace/projects/{}/orgs/acme", notes["id"].as_str().unwrap()), Some(json!({ "role": "viewer" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "cat isn't in acme, and isn't told it exists");
    assert_eq!(api.call_as(bob, Method::PUT, &share, Some(json!({ "role": "owner" }))).await.0, StatusCode::BAD_REQUEST);
    // ann's tab is open before the org is shared with for the first time.
    api.ws.sequence().unwrap();
    let mut live = api.live(ann, None).await;
    let told = tokio::spawn(async move {
        let (_, came) = live.until("group.role_set").await;
        let (_, went) = live.until("group.role_removed").await;
        (came, went)
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (s, r) = api.call_as(bob, Method::PUT, &share, Some(json!({ "role": "viewer" }))).await;
    assert_eq!((s, r["name"].as_str(), r["role"].as_str(), r["members"].as_i64()), (StatusCode::OK, Some("Acme"), Some("viewer"), Some(3)), "{r}");

    // ann is in with that role, and sees whose sharing it is; it's bob's still.
    let (s, seen) = sees(ann).await;
    assert_eq!((s, seen["owner"].as_str(), seen["role"].as_str()), (StatusCode::OK, Some("usr_bob"), Some("viewer")), "{seen}");
    let (_, list) = api.call_as(ann, Method::GET, "/v1/workspace/projects", None).await;
    for p in [&seen, &list[0]] {
        assert_eq!((p["shared_with"][0]["name"].as_str(), p["shared_with"][0]["role"].as_str(), p["shared_with"][0]["by"].as_str()), (Some("acme"), Some("viewer"), Some("bob")), "{p}");
    }
    let (_, groups) = api.call_as(ann, Method::GET, "/v1/workspace/groups", None).await;
    assert_eq!(groups, json!([]), "the org's people aren't a group to pick or change");
    let group = r["group"].as_str().unwrap();
    let (s, e) = api.call(Method::PUT, &format!("/v1/workspace/groups/{group}/members/usr_cat"), None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("managed")), "nobody is in it but through the org");

    // Whoever joins the org is in, whoever leaves it is out, and what they hold themselves stays.
    assert_eq!(sees(cat).await.0, StatusCode::NOT_FOUND);
    join("cat", "member").await;
    assert_eq!(sees(cat).await.0, StatusCode::OK);
    api.call_as(ann, Method::DELETE, "/v1/orgs/acme/members/usr_cat", None).await;
    assert_eq!(sees(cat).await.0, StatusCode::NOT_FOUND);

    // Another role, in the same place; and the org's side takes it out, which a member can't.
    join("cat", "member").await;
    let (s, r) = api.call_as(bob, Method::PUT, &share, Some(json!({ "role": "developer", "environments": ["dev"] }))).await;
    assert_eq!((s, r["role"].as_str(), r["environments"][0].as_str()), (StatusCode::OK, Some("developer"), Some("dev")), "{r}");
    let out = format!("/v1/orgs/acme/shared/{id}");
    assert_eq!(api.call_as(cat, Method::DELETE, &out, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.call_as(dan, Method::DELETE, &out, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!((sees(cat).await.0, sees(bob).await.0), (StatusCode::NOT_FOUND, StatusCode::OK));
    assert_eq!(api.call_as(dan, Method::DELETE, &out, None).await.0, StatusCode::NOT_FOUND);

    let (came, went) = told.await.unwrap();
    assert_eq!((came["project"].as_str(), went["project"].as_str(), went["data"]["reason"].as_str()), (Some(id.as_str()), Some(id.as_str()), Some("org_removed")), "{came} {went}");

    // Shared again, and bob leaves the org: his project goes with him.
    assert_eq!(api.call_as(bob, Method::PUT, &share, Some(json!({ "role": "admin" }))).await.0, StatusCode::OK);
    assert_eq!(sees(ann).await.1["role"], "admin");
    api.call_as(bob, Method::DELETE, "/v1/orgs/acme/members/me", None).await;
    assert_eq!((sees(ann).await.0, sees(bob).await.0), (StatusCode::NOT_FOUND, StatusCode::OK));

    // An org's own project is its people's already: moved in, the sharing is over; then it's shared
    // with another org, until that one is deleted.
    let (_, own) = api.call_as(dan, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "site" }))).await;
    let own = format!("/v1/workspace/projects/{}", own["id"].as_str().unwrap());
    let to_acme = format!("{own}/orgs/acme");
    assert_eq!(api.call_as(dan, Method::PUT, &to_acme, Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
    let (s, _) = api.call_as(dan, Method::POST, &format!("{own}/transfer"), Some(json!({ "org": "acme" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, left) = api.call_as(dan, Method::GET, &format!("{own}/groups"), None).await;
    assert_eq!(left, json!([]));
    assert_eq!(api.call_as(dan, Method::PUT, &to_acme, Some(json!({ "role": "viewer" }))).await.0, StatusCode::CONFLICT);
    api.call_as(dan, Method::POST, "/v1/orgs", Some(json!({ "name": "rocket" }))).await;
    assert_eq!(api.call_as(dan, Method::PUT, &format!("{own}/orgs/rocket"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
    assert_eq!(api.call_as(dan, Method::DELETE, "/v1/orgs/rocket", None).await.0, StatusCode::NO_CONTENT);
    let (_, left) = api.call_as(dan, Method::GET, &format!("{own}/groups"), None).await;
    assert_eq!(left, json!([]));
}

/// roll apps, which says itself which project an app is in (here `prj_…` is the app's id after `svc_`).
struct Kept;

impl roll_workspace::Owners for Kept {
    fn trusts(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
    fn owns(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
    fn kept_in(&self, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<Option<String>> {
        Ok((kind == roll_workspace::Kind::Service).then(|| r#ref.trim_start_matches("svc_").to_string()))
    }
}

/// docs/workspace.md, "Sharing one thing": one database of ann's project stands on bob's team's
/// canvas while it's shared, whoever's change ends it.
#[tokio::test]
async fn one_thing_is_on_another_projects_canvas_while_its_shared() {
    let api = Api::new();
    api.ws.set_owners(Arc::new(Kept));
    let (ann, bob, cat) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"));
    let made = async |who, name: &str| api.call_as(who, Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await.1["id"].as_str().unwrap().to_string();
    let invite = async |by, to: &str, who: &str, role: &str| {
        let (_, inv) = api.call_as(by, Method::POST, &format!("/v1/workspace/projects/{to}/invites"), Some(json!({ "email": format!("{who}@example.com"), "role": role }))).await;
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(api.call_as(Some(&format!("usr_{who}")), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    };
    let (shop, team, other) = (made(ann, "shop").await, made(bob, "team").await, made(ann, "other").await);
    let at = |project: &str, card: &str| format!("/v1/workspace/projects/{project}/resources/{card}");
    let home = async |project: &str, card: &str| {
        assert_eq!(api.call(Method::PUT, &at(project, card), Some(json!({ "x": 10, "y": 20 }))).await.0, StatusCode::OK);
        assert_eq!(api.call(Method::PUT, &format!("/v1/workspace/projects/{project}/homes/{card}"), None).await.0, StatusCode::OK);
    };
    home(&shop, "postgres/orders").await;
    home(&shop, "redis/cache").await;
    let to = |card: &str, with: &str| format!("{}/shares/{with}", at(&shop, card));
    let share = async |who, card: &str, with: &str, access: &str| api.call_as(who, Method::PUT, &to(card, with), Some(json!({ "access": access }))).await;
    let card = async |who, project: &str, kind: &str| {
        let (_, p) = api.call_as(who, Method::GET, &format!("/v1/workspace/projects/{project}"), None).await;
        p["resources"].as_array().into_iter().flatten().find(|c| c["kind"] == kind).cloned().unwrap_or(Value::Null)
    };

    // ann isn't in the team, then only its developer: nobody puts a card on a canvas that isn't theirs.
    assert_eq!(share(ann, "postgres/orders", &team, "use").await.0, StatusCode::NOT_FOUND);
    invite(bob, &team, "ann", "developer").await;
    assert_eq!(share(ann, "postgres/orders", &team, "use").await.0, StatusCode::FORBIDDEN);
    let (_, ms) = api.call_as(bob, Method::PATCH, &format!("/v1/workspace/projects/{team}/members/usr_ann"), Some(json!({ "role": "admin" }))).await;
    assert_eq!(ms["role"], "admin");
    // A developer of the project it belongs to doesn't share it.
    invite(ann, &shop, "cat", "developer").await;
    invite(bob, &team, "cat", "admin").await;
    assert_eq!(share(cat, "postgres/orders", &team, "view").await.0, StatusCode::FORBIDDEN);
    for (c, access) in [("postgres/orders", "own"), ("bucket/assets", "view"), (format!("service/svc_{shop}").as_str(), "use")] {
        let (s, e) = share(ann, c, &team, access).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{c} {access}: {e}");
    }
    assert_eq!(share(ann, "redis/nobodys", &team, "view").await.0, StatusCode::NOT_FOUND);

    let before = api.head(bob).await;
    let (s, r) = share(ann, "postgres/orders", &team, "use").await;
    assert_eq!((s, r["project"].as_str(), r["name"].as_str(), r["access"].as_str(), r["by"].as_str()), (StatusCode::OK, Some(team.as_str()), Some("team"), Some("use"), Some("ann")), "{r}");
    let here = card(bob, &team, "postgres").await;
    assert_eq!((here["ref"].as_str(), &here["shared_from"]), (Some("orders"), &json!({ "access": "use", "by": "ann" })), "{here}");
    assert!(!here.to_string().contains(&shop) && here.get("home").is_none(), "never which project it's in: {here}");
    assert_eq!(card(ann, &shop, "postgres").await["shared_to"][0]["name"], "team");
    assert!(card(cat, &shop, "postgres").await.get("shared_to").is_none(), "for whoever manages it");
    let (_, told) = api.feed(bob, &before).await;
    assert_eq!((kinds(&told), &told["events"][0]["data"]["shared"]), (vec!["resource.placed orders".to_string()], &json!(true)), "{told}");
    // It's moved on the team's canvas, where it stands on ann's as before; and is nobody's there to pass on or home.
    let (_, moved) = api.call_as(bob, Method::PATCH, &format!("/v1/workspace/projects/{team}/canvas"), Some(json!({ "positions": { "postgres:orders": { "x": 500, "y": 60 } } }))).await;
    assert_eq!(moved["moved"], json!(["postgres:orders"]));
    assert_eq!((&card(bob, &team, "postgres").await["x"], &card(ann, &shop, "postgres").await["x"]), (&json!(500.0), &json!(10.0)));
    let bobs = made(bob, "bobs").await;
    let (s, _) = api.call_as(bob, Method::PUT, &format!("{}/shares/{bobs}", at(&team, "postgres/orders")), Some(json!({ "access": "view" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(!api.ws.trusts(&api.ws.get(roll_workspace::Scope::All, &team).unwrap(), roll_workspace::Kind::Postgres, "orders"));
    let rules = |who: &str| api.ws.shared_with_person(who, &api.ws.memberships_of(who).unwrap()).unwrap();
    assert_eq!(rules("usr_bob").iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["orders"]);

    // The team's side takes it off, without touching it; shared again, its own side stops.
    assert_eq!(api.call_as(cat, Method::DELETE, &at(&team, "postgres/orders"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!((card(bob, &team, "postgres").await, card(ann, &shop, "postgres").await["ref"].as_str()), (Value::Null, Some("orders")));
    assert!(rules("usr_bob").is_empty());
    share(ann, "postgres/orders", &team, "view").await;
    let before = api.head(bob).await;
    assert_eq!(api.call_as(bob, Method::DELETE, &to("postgres/orders", &team), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.call_as(ann, Method::DELETE, &to("postgres/orders", &team), None).await.0, StatusCode::NO_CONTENT);
    let (_, told) = api.feed(bob, &before).await;
    assert_eq!((kinds(&told), &told["events"][0]["data"]["reason"]), (vec!["resource.removed orders".to_string()], &json!("unshared")));
    assert_eq!(api.call_as(ann, Method::DELETE, &to("postgres/orders", &team), None).await.0, StatusCode::NOT_FOUND);

    // It ends when the thing moves, and when it's deleted.
    share(ann, "postgres/orders", &team, "use").await;
    share(ann, "redis/cache", &team, "use").await;
    assert_eq!(rules("usr_bob").len(), 2);
    home(&other, "postgres/orders").await;
    assert_eq!(card(bob, &team, "postgres").await, Value::Null);
    api.ws.forget_resource(roll_workspace::Kind::Redis, "cache").unwrap();
    assert!(card(bob, &team, "redis").await.is_null() && rules("usr_bob").is_empty());

    // An app is shared to view. ann out of the team: what's hers is off its canvas, and back with her.
    let app = format!("service/svc_{shop}");
    assert_eq!(api.call(Method::PUT, &at(&shop, &app), Some(json!({ "x": 0, "y": 0 }))).await.0, StatusCode::OK);
    assert_eq!(share(ann, &app, &team, "view").await.0, StatusCode::OK);
    assert!(!card(bob, &team, "service").await.is_null());
    api.call_as(bob, Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_ann"), None).await;
    assert!(card(bob, &team, "service").await.is_null() && rules("usr_bob").is_empty());
    invite(bob, &team, "ann", "viewer").await;
    assert!(!card(bob, &team, "service").await.is_null());

    // The team becomes an org's: what was shared with bob's own isn't shared with the org's people.
    api.call_as(bob, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    assert_eq!(api.call_as(bob, Method::POST, &format!("/v1/workspace/projects/{team}/transfer"), Some(json!({ "org": "acme" }))).await.0, StatusCode::OK);
    assert!(card(bob, &team, "service").await.is_null());
}

/// Two nodes changing roles in one project while a follower on each reads after its cursor: rows
/// commit in `seq` order, so no follower ever passes one that commits later.
#[test]
fn two_nodes_changing_roles_never_leave_a_gap_a_follower_has_passed() {
    use roll_workspace::{Actor, EventsQuery, Scope, Workspace};
    let dir = tempfile::tempdir().unwrap();
    let target = code_sql::Target::Sqlite(dir.path().join("workspace.db"));
    let node = || {
        let ws = Arc::new(Workspace::new(code_sql::Db::open_or_test(&target, "workspace").unwrap()).unwrap());
        ws.set_people(Arc::new(People));
        ws
    };
    let (a, b) = (node(), node());
    let project = a.create("", "race", "", None).unwrap().id;
    for user in ["bob", "carol"] {
        let (_, url) = a.invite(&Actor::operator(), &project, &format!("{user}@example.com"), "developer", None).unwrap();
        a.accept(&format!("usr_{user}"), url.split("token=").nth(1).unwrap(), None).unwrap();
    }
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = [(a.clone(), "usr_bob"), (b.clone(), "usr_carol"), (a.clone(), "usr_carol"), (b.clone(), "usr_bob")]
        .into_iter()
        .enumerate()
        .map(|(n, (ws, user))| {
            let project = project.clone();
            std::thread::spawn(move || {
                for i in 0..15 {
                    let role = if (i + n) % 2 == 0 { "viewer" } else { "admin" };
                    ws.set_role(&Actor::operator(), &project, user, role, None).unwrap();
                }
            })
        })
        .collect();
    let follow = |ws: Arc<Workspace>| {
        let (done, project) = (done.clone(), project.clone());
        std::thread::spawn(move || {
            let (mut seen, mut after) = (Vec::new(), 0);
            loop {
                let last = done.load(std::sync::atomic::Ordering::SeqCst);
                let page = ws.events(Scope::All, &project, EventsQuery { after: Some(after), limit: Some(3), ..Default::default() }, true).unwrap();
                seen.extend(page.events.iter().map(|e| e.seq));
                after = page.next;
                if last && page.events.is_empty() {
                    return seen;
                }
            }
        })
    };
    let followers = [follow(a.clone()), follow(b.clone())];
    for w in writers {
        w.join().unwrap();
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let all: Vec<i64> = a.events(Scope::All, &project, EventsQuery { limit: Some(500), ..Default::default() }, true).unwrap().events.iter().map(|e| e.seq).collect();
    assert_eq!(all, (1..=all.len() as i64).collect::<Vec<_>>(), "no gaps");
    assert!(all.len() > 6, "two invites' three events each, then the role changes that changed a role: {}", all.len());
    for f in followers {
        assert_eq!(f.join().unwrap(), all);
    }
}

/// What a guardrail names stays in its project, decided again inside the write: rolld's gate asked
/// while the thing was somewhere else, and another call moved it in before this one wrote.
#[tokio::test]
async fn a_move_is_decided_again_where_its_written() {
    use roll_workspace::{Actor, Error, Kind, Scope, Way};
    let api = Api::new();
    let ws = &api.ws;
    let [shop, blog] = ["shop", "blog"].map(|n| ws.create("", n, "", None).unwrap().id);
    let rule: roll_auth::scope::Rule = serde_json::from_value(json!({ "product": "postgres", "resources": [{ "project": shop }], "actions": { "delete": "allow" } })).unwrap();
    let fixed = roll_auth::Fixed::new(vec![roll_auth::FixedBy { index: 0, rule, text: "never delete postgres".into() }]);
    let put = |project: &str| ws.place(Scope::All, project, Kind::Postgres, "pa", 0.0, 0.0).map(drop);
    put(&blog).unwrap();
    let moved = Way::Onto { project: &blog, kind: Kind::Postgres, r#ref: "pa" };
    assert_eq!(ws.leaving(moved).unwrap(), [], "the gate asks: nothing leaves shop");
    put(&shop).unwrap();

    let held = |r: roll_workspace::Result<()>| assert!(matches!(&r, Err(Error::Refused(why)) if why.status == 403 && why.code == "policy_never"), "{r:?}");
    held(ws.place_unless(Scope::All, &blog, Kind::Postgres, "pa", 0.0, 0.0, &fixed).map(drop));
    held(ws.remove_unless(Scope::All, &shop, Kind::Postgres, "pa", &fixed));
    ws.set_home(&Actor::operator(), &shop, Kind::Postgres, "pa", false).unwrap();
    held(ws.set_home(&Actor { fixed: fixed.clone(), ..Actor::operator() }, &blog, Kind::Postgres, "pa", false));
    let (parts, ()) = Request::builder().extension(fixed).body(()).unwrap().into_parts();
    held(ws.delete(Scope::All, &shop, &parts));
    let p = ws.get(Scope::All, &shop).unwrap();
    assert_eq!((p.resources.len(), ws.home_of(Kind::Postgres, "pa").unwrap()), (1, Some(shop)), "nothing moved");
}

/// Queues go over from names to ids: `shop` has the id `vh_shop`; `taken` is a name that means another one by now.
struct TwoNames;

impl roll_workspace::Owners for TwoNames {
    fn trusts(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
    fn owns(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
        false
    }
    fn canonical(&self, kind: roll_workspace::Kind, r#ref: &str) -> Option<String> {
        self.refs(kind, r#ref).into_iter().next()
    }
    fn refs(&self, _: roll_workspace::Kind, r#ref: &str) -> Vec<String> {
        let all: &[&str] = match r#ref {
            "shop" | "vh_shop" => &["shop", "vh_shop"],
            "taken" => &[],
            other => &[other],
        };
        all.iter().map(|r| r.to_string()).collect()
    }
}

/// A card is found by the name and by the id, whichever of the two it has, and by no name that isn't good for it any more.
#[tokio::test]
async fn a_card_is_found_by_either_of_its_names() {
    use roll_workspace::{Kind, Scope};
    let api = Api::new();
    let [a, b, c] = ["a", "b", "c"].map(|n| api.ws.create("", n, "", None).unwrap().id);
    // As a node of the next version has it.
    api.ws.place(Scope::All, &b, Kind::Queue, "vh_shop", 0.0, 0.0).unwrap();
    api.ws.place(Scope::All, &c, Kind::Queue, "taken", 0.0, 0.0).unwrap();
    api.ws.set_owners(std::sync::Arc::new(TwoNames));
    for r in ["shop", "vh_shop"] {
        assert_eq!(api.ws.projects_of("queue", r).unwrap(), std::slice::from_ref(&b), "{r}");
    }
    assert!(api.ws.projects_of("queue", "taken").unwrap().is_empty());
    assert!(api.ws.place(Scope::All, &a, Kind::Queue, "taken", 0.0, 0.0).is_err());
    // Taken off by its name.
    api.ws.remove(Scope::All, &b, Kind::Queue, "shop").unwrap();
    assert!(api.ws.projects_of("queue", "vh_shop").unwrap().is_empty());
    // Put there by its id, it's kept by its name.
    assert_eq!(api.ws.place(Scope::All, &a, Kind::Queue, "vh_shop", 0.0, 0.0).unwrap().r#ref, "shop");
}

/// An org made under another (docs/orgs.md, "Affiliated organisations"): its own name, with the
/// other's people in it as they are there, from the write that puts them there to the one that
/// takes them out; on its own again it keeps an owner.
#[tokio::test]
async fn an_affiliated_org_has_the_others_people_while_they_are_there() {
    let api = Api::new();
    api.ws.set_org_owners(Arc::new(CodeOwners));
    let (ann, bob, cat, dan) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"), Some("usr_dan"));
    let join = async |org: &str, who: &str, role: &str| {
        let (s, inv) = api.call_as(ann, Method::POST, &format!("/v1/orgs/{org}/invites"), Some(json!({ "handle": who, "role": role }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let (s, m) = api.call_as(Some(&format!("usr_{who}")), Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;
        assert_eq!(s, StatusCode::OK, "{m}");
    };
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    join("acme", "bob", "admin").await;
    join("acme", "cat", "member").await;
    let (s, _) = api.call_as(cat, Method::POST, "/v1/orgs/acme/affiliated", Some(json!({ "name": "rocket" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a member makes none");
    let (s, rocket) = api.call_as(bob, Method::POST, "/v1/orgs/acme/affiliated", Some(json!({ "name": "rocket", "display_name": "Rocket" }))).await;
    assert_eq!((s, rocket["role"].as_str(), rocket["members"].as_i64()), (StatusCode::CREATED, Some("admin"), Some(3)), "{rocket}");
    let role = async |who: &str| api.call_as(Some(who), Method::GET, "/v1/orgs/rocket", None).await.1["role"].as_str().map(String::from);
    assert_eq!((role("usr_ann").await.as_deref(), role("usr_cat").await.as_deref()), (Some("owner"), Some("member")));
    let (_, members) = api.call_as(ann, Method::GET, "/v1/orgs/rocket/members", None).await;
    assert!(members.as_array().unwrap().iter().all(|m| m["direct"] == false && m["via"][0]["name"] == "acme"), "{members}");
    let (_, at) = api.call_as(ann, Method::GET, "/v1/orgs/acme/affiliated", None).await;
    let link = &at["orgs"][0];
    assert_eq!((link["name"].as_str(), link["public"].as_bool(), link["pays"].as_bool(), link["access"].as_str()), (Some("rocket"), Some(false), Some(true), Some("everyone")), "{at}");

    // dan is rocket's alone: he isn't in acme, and nothing tells him of it.
    join("rocket", "dan", "member").await;
    assert_eq!(api.call_as(dan, Method::GET, "/v1/orgs/acme", None).await.0, StatusCode::NOT_FOUND);
    assert!(api.call_as(dan, Method::GET, "/v1/orgs/rocket/affiliated", None).await.1["parent"].is_null());
    let (_, members) = api.call_as(dan, Method::GET, "/v1/orgs/rocket/members", None).await;
    assert!(!members.to_string().contains("acme"), "{members}");

    // A role there changes here with it, and leaving there leaves here.
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme/members/usr_cat", Some(json!({ "role": "admin" }))).await;
    assert_eq!(role("usr_cat").await.as_deref(), Some("admin"));
    let (s, e) = api.call_as(ann, Method::DELETE, "/v1/orgs/rocket/members/usr_bob", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("managed")), "{e}");
    api.call_as(bob, Method::DELETE, "/v1/orgs/acme/members/me", None).await;
    assert_eq!(api.call_as(bob, Method::GET, "/v1/orgs/rocket", None).await.0, StatusCode::NOT_FOUND, "its maker too");
    // An open invite of his works still: he was taken out of acme, not out of rocket.
    join("rocket", "bob", "member").await;

    // One level, and an org others are affiliated with isn't deleted under them.
    let (s, e) = api.call_as(ann, Method::POST, "/v1/orgs/rocket/affiliated", Some(json!({ "name": "moon" }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    let (s, e) = api.call_as(ann, Method::DELETE, "/v1/orgs/acme", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("not_empty")), "{e}");

    // Less access is one side's to say: its members are out, and ann, who ends it, stays its owner.
    let (s, l) = api.call_as(ann, Method::PUT, "/v1/orgs/acme/affiliated/rocket", Some(json!({ "access": "admins" }))).await;
    assert_eq!((s, l["affiliation"]["access"].as_str(), l["ask"].is_null()), (StatusCode::OK, Some("admins"), true), "{l}");
    api.call_as(ann, Method::PATCH, "/v1/orgs/acme/members/usr_cat", Some(json!({ "role": "member" }))).await;
    assert_eq!(api.call_as(cat, Method::GET, "/v1/orgs/rocket", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.call_as(ann, Method::DELETE, "/v1/orgs/rocket/affiliated/acme", None).await.0, StatusCode::NO_CONTENT);
    let (_, members) = api.call_as(ann, Method::GET, "/v1/orgs/rocket/members", None).await;
    let who: std::collections::BTreeMap<&str, &str> = members.as_array().unwrap().iter().map(|m| (m["user"].as_str().unwrap(), m["role"].as_str().unwrap())).collect();
    assert_eq!(who, [("usr_ann", "owner"), ("usr_bob", "member"), ("usr_dan", "member")].into(), "{members}");
    let id = rocket["id"].as_str().unwrap();
    assert_eq!(api.ws.payers(id).unwrap().iter().map(|p| p.2.is_some()).collect::<Vec<_>>(), [true], "who paid until now is kept");
    assert_eq!(api.call_as(ann, Method::DELETE, "/v1/orgs/acme", None).await.0, StatusCode::NO_CONTENT);
}

/// Two orgs that exist: one's owner asks, the other's says yes, and only to what was asked.
#[tokio::test]
async fn two_orgs_are_affiliated_once_an_owner_of_each_says_so() {
    let api = Api::new();
    api.ws.set_org_owners(Arc::new(CodeOwners));
    let (ann, bob, cat) = (Some("usr_ann"), Some("usr_bob"), Some("usr_cat"));
    api.call_as(ann, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await;
    let (_, rocket) = api.call_as(bob, Method::POST, "/v1/orgs", Some(json!({ "name": "rocket" }))).await;
    let owner = rocket["code_owner"].as_str().unwrap().to_string();
    let (_, inv) = api.call_as(bob, Method::POST, "/v1/orgs/rocket/invites", Some(json!({ "handle": "cat", "role": "admin" }))).await;
    api.call_as(cat, Method::POST, &format!("/v1/org-invites/{}/accept", inv["id"].as_str().unwrap()), None).await;

    let (s, l) = api.call_as(ann, Method::PUT, "/v1/orgs/acme/affiliated/rocket", Some(json!({}))).await;
    assert_eq!((s, l["affiliation"].is_null(), l["ask"]["sent"].as_bool()), (StatusCode::OK, true, Some(true)), "{l}");
    let ask = l["ask"]["id"].as_str().unwrap().to_string();
    let answer = format!("/v1/orgs/rocket/affiliated/asks/{ask}/accept");
    assert_eq!(api.ws.shown_affiliations(&owner, None).unwrap().0, None, "nothing yet");
    let (_, at) = api.call_as(bob, Method::GET, "/v1/orgs/rocket/affiliated", None).await;
    let a = &at["asks"][0];
    assert_eq!((a["name"].as_str(), a["as"].as_str(), a["by"].as_str(), a["public"].as_bool(), a["pays"].as_bool(), a["access"].as_str()), (Some("acme"), Some("parent"), Some("ann"), Some(true), Some(false), Some("none")), "{at}");
    assert_eq!(api.call_as(cat, Method::POST, &answer, None).await.0, StatusCode::FORBIDDEN, "an admin doesn't answer");
    assert_eq!(api.call_as(ann, Method::POST, &format!("/v1/orgs/acme/affiliated/asks/{ask}/accept"), None).await.0, StatusCode::FORBIDDEN, "nor whoever asked");
    let (s, at) = api.call_as(bob, Method::POST, &answer, None).await;
    assert_eq!((s, at["parent"]["name"].as_str(), at["asks"].as_array().map(Vec::len)), (StatusCode::OK, Some("acme"), Some(0)), "{at}");
    assert!(api.ws.shown_affiliations(&owner, None).unwrap().0.is_some_and(|p| p.public), "its page says so");
    assert_eq!(api.call_as(ann, Method::GET, "/v1/orgs/rocket", None).await.0, StatusCode::NOT_FOUND, "and ann isn't in it");

    // More takes both again; the yes to that adds to what there is. Off is either's.
    let (_, l) = api.call_as(bob, Method::PUT, "/v1/orgs/rocket/affiliated/acme", Some(json!({ "pays": true, "public": false }))).await;
    assert_eq!((l["affiliation"]["public"].as_bool(), l["affiliation"]["pays"].as_bool(), l["ask"]["pays"].as_bool(), l["ask"]["public"].as_bool()), (Some(false), Some(false), Some(true), Some(false)), "{l}");
    assert_eq!(api.ws.shown_affiliations(&owner, None).unwrap().0, None, "not shown from then on");
    assert!(api.ws.shown_affiliations(&owner, Some("usr_cat")).unwrap().0.is_some_and(|p| !p.public), "but rocket's admins know");
    let (s, _) = api.call_as(ann, Method::POST, &format!("/v1/orgs/acme/affiliated/asks/{}/accept", l["ask"]["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::OK);
    let acme = api.ws.org_id("acme").unwrap().unwrap();
    assert_eq!(api.ws.pays_for(&acme).unwrap(), vec![rocket["id"].as_str().unwrap()]);

    // A no holds: the same org doesn't ask again at once.
    api.call_as(bob, Method::DELETE, "/v1/orgs/rocket/affiliated/acme", None).await;
    let (_, l) = api.call_as(ann, Method::PUT, "/v1/orgs/acme/affiliated/rocket", Some(json!({}))).await;
    let ask = l["ask"]["id"].as_str().unwrap();
    assert_eq!(api.call_as(bob, Method::DELETE, &format!("/v1/orgs/rocket/affiliated/asks/{ask}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.call_as(ann, Method::PUT, "/v1/orgs/acme/affiliated/rocket", Some(json!({}))).await.0, StatusCode::CONFLICT);
}
