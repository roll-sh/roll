//! The Bitbucket client against a mock Bitbucket, and its webhooks against deliveries shaped as
//! Atlassian documents them in "Event payloads"
//! (https://support.atlassian.com/bitbucket-cloud/docs/event-payloads/): the fixtures in
//! `fixtures/bitbucket/` are each event's payload with that page's entity samples filled in.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use code_forge::bitbucket::{self, Client, Credentials, HOOK_EVENTS};
use code_forge::{
    ChangeState, CommitState, CommitStatus, Event, Forge, ForgeError, Headers, HookSpec, NewChange, PageRequest, Position, PushDraft, RepoPath, Secret, Side,
    Thread, Verdict, MAX_BODY,
};
use code_forge::event::RepositoryChange;
use code_forge::body::Body as B;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ── the mock ──

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    auth: String,
    body: Value,
}

impl Seen {
    fn q(&self, name: &str) -> Vec<&str> {
        self.query.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }
}

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct Mock {
    routes: Arc<Mutex<HashMap<(String, String), Reply>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    base: String,
}

impl Mock {
    async fn start() -> Mock {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = Mock { base: format!("http://{}/2.0", listener.local_addr().unwrap()), ..Mock::default() };
        let app = axum::Router::new().fallback(handle).with_state(mock.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        mock
    }

    /// Answer `method path` (the path as sent, percent-encoded, without the query) with `body`.
    fn on(&self, method: &str, path: &str, status: u16, body: Value) {
        self.reply(method, path, Reply { status, headers: vec![], body: serde_json::to_vec(&body).unwrap() });
    }

    fn reply(&self, method: &str, path: &str, reply: Reply) {
        self.routes.lock().unwrap().insert((method.into(), format!("/2.0{path}")), reply);
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    fn client(&self, credentials: Credentials) -> Client {
        Client::with_api(reqwest::Client::new(), &self.base, "acme", credentials).unwrap()
    }

    /// A URL on the mock, as Bitbucket's `next` links are full URLs.
    fn link(&self, rest: &str) -> String {
        format!("{}{rest}", self.base)
    }
}

async fn handle(State(m): State<Mock>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let query = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    m.seen.lock().unwrap().push(Seen {
        method: method.to_string(),
        path: uri.path().to_owned(),
        query,
        auth: headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned(),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let reply = m.routes.lock().unwrap().get(&(method.to_string(), uri.path().to_owned())).cloned();
    match reply {
        Some(r) => {
            let mut res = (StatusCode::from_u16(r.status).unwrap(), r.body).into_response();
            for (k, v) in r.headers {
                res.headers_mut().insert(k, v.parse().unwrap());
            }
            res
        }
        None => (StatusCode::NOT_FOUND, r#"{"type": "error", "error": {"message": "Resource not found"}}"#).into_response(),
    }
}

fn access_token() -> Credentials {
    Credentials::AccessToken(Secret::new("ATCTT3xFfGN0-access"))
}

fn api_token() -> Credentials {
    Credentials::ApiToken { email: Some("ada@example.com".into()), token: Secret::new("ATATT3xFfGF0-api") }
}

fn repo() -> RepoPath {
    RepoPath("acme/widgets".into())
}

fn repository(full_name: &str, uuid: &str) -> Value {
    json!({
        "type": "repository",
        "uuid": uuid,
        "full_name": full_name,
        "description": "Widgets",
        "is_private": true,
        "mainbranch": { "type": "branch", "name": "main" },
        "links": {
            "html": { "href": format!("https://bitbucket.org/{full_name}") },
            "clone": [
                { "name": "https", "href": format!("https://ada@bitbucket.org/{full_name}.git") },
                { "name": "ssh", "href": format!("git@ssh.bitbucket.org:{full_name}.git") }
            ]
        }
    })
}

fn pull_request(id: u64, state: &str, source_repo: &str, short: &str) -> Value {
    json!({
        "type": "pullrequest",
        "id": id,
        "title": format!("PR {id}"),
        "description": "",
        "state": state,
        "draft": false,
        "author": { "type": "user", "uuid": "{d301aafa-d676-4ee0-88be-962be7417567}", "nickname": "ada", "display_name": "Ada Lovelace" },
        "source": {
            "branch": { "name": format!("topic-{id}") },
            "commit": { "hash": short },
            "repository": { "full_name": source_repo, "links": { "html": { "href": format!("https://bitbucket.org/{source_repo}") } } }
        },
        "destination": {
            "branch": { "name": "main" },
            "commit": { "hash": "ce5965ddd289" },
            "repository": { "full_name": "acme/widgets", "links": { "html": { "href": "https://bitbucket.org/acme/widgets" } } }
        },
        "updated_on": "2026-12-01T10:00:00.000000+00:00",
        "links": { "html": { "href": format!("https://bitbucket.org/acme/widgets/pull-requests/{id}") } }
    })
}

const FULL: &str = "d3022fc0ca3d6c4b9e2a17f7b1a2c3d4e5f60718";

// ── repositories and credentials ──

#[tokio::test]
async fn a_repository_is_read_listed_and_found_by_uuid() {
    let m = Mock::start().await;
    let uuid = "{673a6070-3421-46c9-9d48-90745f7bfe8e}";
    m.on("GET", "/repositories/acme/widgets", 200, repository("acme/widgets", uuid));
    m.on("GET", "/user/workspaces/acme/permissions/repositories", 200, json!({ "values": [{ "type": "repository_permission", "permission": "write" }] }));
    let c = m.client(api_token());

    let r = c.repository(&repo()).await.unwrap();
    assert_eq!((r.id.as_str(), r.path.as_str(), r.default_branch.as_deref(), r.private), (uuid, "acme/widgets", Some("main"), true));
    // The clone URL carries no account; git gets one from `git_credentials`.
    assert_eq!(r.clone_url, "https://bitbucket.org/acme/widgets.git");
    assert_eq!(r.can_push, Some(true));
    let seen = m.take();
    use base64::Engine as _;
    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("ada@example.com:ATATT3xFfGF0-api"));
    assert!(seen.iter().all(|s| s.auth == basic), "{seen:?}");
    assert_eq!(seen[1].q("q"), [r#"repository.full_name="acme/widgets""#]);

    // An access token is a bot: Bearer, and the host doesn't say what it may do.
    m.on("GET", "/repositories/%7B%7D/%7B673a6070-3421-46c9-9d48-90745f7bfe8e%7D", 200, repository("acme/widgets-renamed", uuid));
    let r = m.client(access_token()).repository(&RepoPath(uuid.into())).await.unwrap();
    assert_eq!((r.path.as_str(), r.can_push), ("acme/widgets-renamed", None));
    assert_eq!(m.take()[0].auth, "Bearer ATCTT3xFfGN0-access");

    // The picker: the person's repositories, newest first, searched, a page at a time.
    let next = m.link("/repositories/acme?page=2&pagelen=2");
    m.on("GET", "/repositories/acme", 200, json!({ "values": [repository("acme/a", "{1}"), repository("acme/b", "{2}")], "next": next }));
    let page = c.repositories(PageRequest { cursor: None, limit: 2, search: Some("wid\"get".into()) }).await.unwrap();
    assert_eq!(page.items.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["acme/a", "acme/b"]);
    assert_eq!(page.next.as_deref(), Some(next.as_str()));
    let s = &m.take()[0];
    assert_eq!((s.q("pagelen"), s.q("role"), s.q("sort"), s.q("q")), (vec!["2"], vec!["member"], vec!["-updated_on"], vec![r#"name~"wid\"get""#]));
    c.repositories(PageRequest { cursor: page.next, ..Default::default() }).await.unwrap();
    assert_eq!(m.take()[0].q("page"), ["2"]);
}

#[tokio::test]
async fn git_authenticates_with_each_tokens_own_username() {
    let m = Mock::start().await;
    let git = m.client(access_token()).git_credentials(&repo()).await.unwrap().unwrap();
    assert_eq!((git.username.as_str(), git.password.expose()), ("x-token-auth", "ATCTT3xFfGN0-access"));
    let git = m.client(api_token()).git_credentials(&repo()).await.unwrap().unwrap();
    assert_eq!((git.username.as_str(), git.password.expose()), ("x-bitbucket-api-token-auth", "ATATT3xFfGF0-api"));
    for shown in [format!("{git:?}"), format!("{:?}", api_token()), format!("{:?}", m.client(api_token()))] {
        assert!(!shown.contains("ATATT3xFfGF0-api"), "{shown}");
    }
}

#[tokio::test]
async fn protection_and_push_rights() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    m.on("GET", "/repositories/acme/widgets/branch-restrictions", 200, json!({ "values": [
        { "kind": "push", "branch_match_kind": "glob", "pattern": "release/*" },
        { "kind": "push", "branch_match_kind": "branching_model", "branch_type": "production", "pattern": "" },
        { "kind": "force", "branch_match_kind": "glob", "pattern": "*" }
    ]}));
    m.on("GET", "/repositories/acme/widgets/effective-branching-model", 200, json!({
        "development": { "name": "main", "use_mainbranch": true },
        "production": { "name": "live", "use_mainbranch": false },
        "branch_types": [{ "kind": "feature", "prefix": "feature/" }]
    }));
    assert_eq!(c.branch_protected(&repo(), "release/2.0").await.unwrap(), Some(true));
    assert_eq!(c.branch_protected(&repo(), "live").await.unwrap(), Some(true));
    // A force-push rule doesn't stop pushes.
    assert_eq!(c.branch_protected(&repo(), "main").await.unwrap(), Some(false));
    assert_eq!(m.seen()[0].q("kind"), ["push"]);
    // Without repository admin Bitbucket won't say.
    m.on("GET", "/repositories/acme/widgets/branch-restrictions", 403, json!({ "type": "error", "error": { "message": "Forbidden" } }));
    assert_eq!(c.branch_protected(&repo(), "main").await.unwrap(), None);

    m.take();
    m.on("GET", "/workspaces/acme/permissions/repositories/widgets", 200, json!({ "values": [{ "permission": "admin" }] }));
    assert!(c.can_push(&repo(), "{d301aafa-d676-4ee0-88be-962be7417567}").await.unwrap());
    assert_eq!(m.take()[0].q("q"), [r#"user.uuid="{d301aafa-d676-4ee0-88be-962be7417567}""#]);
    m.on("GET", "/workspaces/acme/permissions/repositories/widgets", 200, json!({ "values": [{ "permission": "read" }] }));
    assert!(!c.can_push(&repo(), "557058:c0b72ad0").await.unwrap());
    assert_eq!(m.take()[0].q("q"), [r#"user.account_id="557058:c0b72ad0""#]);
    m.on("GET", "/workspaces/acme/permissions/repositories/widgets", 200, json!({ "values": [] }));
    assert!(!c.can_push(&repo(), "{someone-else}").await.unwrap());
    assert!(matches!(c.can_push(&repo(), "x\" OR permission=\"admin").await, Err(ForgeError::Invalid(_))));
}

// ── pull requests ──

#[tokio::test]
async fn pull_requests_come_with_full_hashes_and_forks_recognised() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    // A deleted fork's pull request names no source repository.
    let mut gone = pull_request(5, "OPEN", "grace/widgets", "d3022fc0ca3d");
    gone["source"]["repository"] = Value::Null;
    m.on("GET", "/repositories/acme/widgets/pullrequests", 200, json!({ "values": [
        pull_request(1, "OPEN", "acme/widgets", "d3022fc0ca3d"),
        pull_request(2, "DECLINED", "grace/widgets", "d3022fc0ca3d"),
        pull_request(3, "SUPERSEDED", "acme/widgets", "0123456789ab"),
        pull_request(4, "MERGED", "acme/widgets", "d3022fc0ca3d"),
        gone
    ]}));
    m.on("GET", "/repositories/acme/widgets/commit/d3022fc0ca3d", 200, json!({ "hash": FULL }));

    let page = c.changes(&repo(), Some("2026-12-01T11:00:00+01:00"), PageRequest::default()).await.unwrap();
    let list = m.take();
    let s = &list[0];
    assert_eq!(s.q("state"), ["OPEN", "MERGED", "DECLINED", "SUPERSEDED"]);
    assert_eq!(s.q("q"), ["updated_on>=2026-12-01T10:00:00.000000Z"]);
    assert_eq!((s.q("sort"), s.q("pagelen")), (vec!["updated_on"], vec!["50"]));
    // One lookup per short hash: the rest come from the cache; a commit that's gone keeps its short one.
    assert_eq!(list.iter().filter(|s| s.path.contains("/commit/")).count(), 2);
    assert_eq!(list.iter().find(|s| s.path.contains("/commit/")).unwrap().q("fields"), ["hash"]);

    let [same, fork, superseded, merged, gone] = &page.items[..] else { panic!("{:?}", page.items) };
    assert_eq!((same.outside, fork.outside, gone.fork.as_deref(), gone.outside), (false, false, None, true), "a deleted fork's code is outside");
    assert_eq!((same.head_sha.as_str(), same.state, same.fork.as_deref(), same.head_clone_url.as_deref()), (FULL, ChangeState::Open, None, None));
    assert_eq!((same.head_ref.as_str(), same.base_ref.as_str()), ("topic-1", "main"));
    // Told by its uuid, shown by its nickname.
    assert_eq!((same.author.as_deref(), same.author_name.as_deref()), (Some("{d301aafa-d676-4ee0-88be-962be7417567}"), Some("ada")));
    assert_eq!((fork.state, fork.fork.as_deref()), (ChangeState::Closed, Some("grace/widgets")));
    assert_eq!(fork.head_clone_url.as_deref(), Some("https://bitbucket.org/grace/widgets.git"));
    assert_eq!((superseded.state, superseded.head_sha.as_str()), (ChangeState::Closed, "0123456789ab"));
    assert_eq!(merged.state, ChangeState::Merged);

    // First sight: open ones only.
    c.changes(&repo(), None, PageRequest { limit: 500, ..Default::default() }).await.unwrap();
    let s = &m.take()[0];
    assert_eq!((s.q("state"), s.q("q"), s.q("pagelen")), (vec!["OPEN"], Vec::<&str>::new(), vec!["50"]));
    assert!(matches!(c.changes(&repo(), Some("yesterday"), PageRequest::default()).await, Err(ForgeError::Invalid(_))));
}

/// Each participant's verdict now, read from the pull request itself (one per person).
#[tokio::test]
async fn participants_verdicts_are_read_from_the_pull_request() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    let mut pr = pull_request(9, "OPEN", "acme/widgets", FULL);
    pr["participants"] = json!([
        { "user": { "uuid": "{a}" }, "approved": true, "state": "approved" },
        { "user": { "uuid": "{b}" }, "approved": false, "state": "changes_requested" },
        { "user": { "uuid": "{c}" }, "approved": false, "state": null }
    ]);
    m.on("GET", "/repositories/acme/widgets/pullrequests/9", 200, pr.clone());
    let now = c.reviews(&repo(), 9).await.unwrap();
    assert_eq!(now.iter().map(|d| (d.id.as_str(), d.verdict)).collect::<Vec<_>>(), [("verdict:{a}", Verdict::Approve), ("verdict:{b}", Verdict::RequestChanges)]);
    // More verdicts than roll reads: too many, never the first hundred taken for all of them.
    pr["participants"] = (0..=code_forge::MAX_PAGE).map(|n| json!({ "user": { "uuid": format!("{{u{n}}}") }, "approved": false, "state": "changes_requested" })).collect();
    m.on("GET", "/repositories/acme/widgets/pullrequests/9", 200, pr);
    assert!(matches!(c.reviews(&repo(), 9).await, Err(code_forge::ForgeError::TooMany(_))));
}

#[tokio::test]
async fn pull_requests_are_opened_once_declined_and_commented_on() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    m.on("GET", "/repositories/acme/widgets/pullrequests", 200, json!({ "values": [] }));
    m.on("POST", "/repositories/acme/widgets/pullrequests", 201, pull_request(9, "OPEN", "acme/widgets", FULL));
    let new = NewChange { title: "Fix".into(), body: B::new().roll("Why"), head: "fix".into(), base: "main".into(), draft: true };
    let made = c.open_change(&repo(), &new).await.unwrap();
    assert_eq!((made.number, made.head_sha.as_str()), (9, FULL));
    let seen = m.take();
    assert_eq!(seen[0].q("q"), [r#"source.branch.name="fix" AND destination.branch.name="main""#]);
    assert_eq!(seen[1].method, "POST");
    assert_eq!(seen[1].body, json!({
        "title": "Fix", "description": B::new().roll("Why").render(code_forge::HostKind::Bitbucket), "draft": true,
        "source": { "branch": { "name": "fix" } }, "destination": { "branch": { "name": "main" } }
    }));
    // Again, after it's there: the same one, nothing opened.
    m.on("GET", "/repositories/acme/widgets/pullrequests", 200, json!({ "values": [pull_request(9, "OPEN", "acme/widgets", FULL)] }));
    assert_eq!(c.open_change(&repo(), &new).await.unwrap().number, 9);
    assert!(m.take().iter().all(|s| s.method == "GET"));

    m.on("POST", "/repositories/acme/widgets/pullrequests/9/decline", 200, pull_request(9, "DECLINED", "acme/widgets", FULL));
    c.close_change(&repo(), 9).await.unwrap();
    // Declining one that's already declined is done, not an error.
    m.on("POST", "/repositories/acme/widgets/pullrequests/9/decline", 400, json!({ "type": "error", "error": { "message": "This pull request is already closed." } }));
    m.on("GET", "/repositories/acme/widgets/pullrequests/9", 200, pull_request(9, "DECLINED", "acme/widgets", FULL));
    c.close_change(&repo(), 9).await.unwrap();
    m.on("GET", "/repositories/acme/widgets/pullrequests/9", 200, pull_request(9, "OPEN", "acme/widgets", FULL));
    assert!(matches!(c.close_change(&repo(), 9).await, Err(ForgeError::Refused { status: 400, .. })));
    m.take();

    m.on("POST", "/repositories/acme/widgets/pullrequests/9/comments", 201, json!({ "id": 17, "content": { "raw": "hi" } }));
    m.on("PUT", "/repositories/acme/widgets/pullrequests/9/comments/17", 200, json!({ "id": 17 }));
    assert_eq!(c.comment(&repo(), Thread::Change(9), &B::new().roll("hi")).await.unwrap(), "17");
    c.edit_comment(&repo(), Thread::Change(9), "17", &B::new().roll("bye")).await.unwrap();
    let seen = m.take();
    assert_eq!((seen[0].body.clone(), seen[1].method.as_str(), seen[1].body.clone()), (json!({ "content": { "raw": B::new().roll("hi").render(code_forge::HostKind::Bitbucket) } }), "PUT", json!({ "content": { "raw": B::new().roll("bye").render(code_forge::HostKind::Bitbucket) } })));

    // roll's review: an inline comment on the new or old side, a reply to it, resolving it, and
    // the verdict (an approval takes back a request for changes first).
    m.on("POST", "/repositories/acme/widgets/pullrequests/9/comments", 201, json!({ "id": 21, "content": { "raw": "x" } }));
    let at = Position { path: "src/app.rs".into(), side: Side::Old, line: 4, start_line: 4 };
    assert_eq!(c.start_thread(&repo(), 9, FULL, &at, &B::new().roll("gone?")).await.unwrap(), "21");
    c.reply(&repo(), 9, "21", &B::new().roll("yes")).await.unwrap();
    m.on("POST", "/repositories/acme/widgets/pullrequests/9/comments/21/resolve", 200, json!({}));
    c.resolve_thread(&repo(), 9, "21", true).await.unwrap();
    m.on("POST", "/repositories/acme/widgets/pullrequests/9/approve", 200, json!({}));
    assert!(!c.set_verdict(&repo(), 9, FULL, Verdict::Approve, &B::new().roll("ok"), &[]).await.unwrap().kept_body);
    let seen = m.take();
    assert_eq!(seen[0].body, json!({ "content": { "raw": B::new().roll("gone?").render(code_forge::HostKind::Bitbucket) }, "inline": { "path": "src/app.rs", "from": 4 } }));
    assert_eq!(seen[1].body, json!({ "content": { "raw": B::new().roll("yes").render(code_forge::HostKind::Bitbucket) }, "parent": { "id": 21 } }));
    assert_eq!((seen[2].method.as_str(), seen[2].path.as_str()), ("POST", "/2.0/repositories/acme/widgets/pullrequests/9/comments/21/resolve"));
    let verdict: Vec<(String, String)> = seen[3..].iter().map(|s| (s.method.clone(), s.path.rsplit('/').next().unwrap().to_string())).collect();
    assert_eq!(verdict, [("DELETE".to_string(), "request-changes".to_string()), ("POST".into(), "approve".into())]);
    m.on("GET", "/user", 200, json!({ "uuid": "{11111111-2222-3333-4444-555555555555}", "account_id": "557058:abc" }));
    assert_eq!(c.whoami().await.unwrap().name, "{11111111-2222-3333-4444-555555555555}");
    m.take();

    // No issue tracker: answered before any request.
    assert!(matches!(c.comment(&repo(), Thread::Issue(1), &B::new().roll("x")).await, Err(ForgeError::Unsupported { .. })));
    assert!(matches!(c.issues(&repo(), None, PageRequest::default()).await, Err(ForgeError::Unsupported { .. })));
    assert!(!c.features().issues && c.features().changes && c.features().hooks && c.features().statuses && c.features().listing);
    assert!(m.seen().is_empty());
}

// ── hooks and statuses ──

#[tokio::test]
async fn the_hook_is_made_once_then_updated_then_removed() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    let hook = HookSpec { url: "https://roll.sh/v1/code/hosts/bitbucket/c1".into(), secret: Secret::new("whsec") };
    let other = json!({ "uuid": "{other}", "url": "https://ci.example.com/hook", "events": ["repo:push"] });
    m.on("GET", "/repositories/acme/widgets/hooks", 200, json!({ "values": [other] }));
    m.on("POST", "/repositories/acme/widgets/hooks", 201, json!({ "uuid": "{a1}", "url": hook.url }));
    assert_eq!(c.ensure_hook(&repo(), &hook).await.unwrap(), "{a1}");
    let made = m.take().pop().unwrap();
    assert_eq!(made.method, "POST");
    assert_eq!(made.body, json!({ "description": "roll", "url": hook.url, "active": true, "secret": "whsec", "events": HOOK_EVENTS }));

    m.on("GET", "/repositories/acme/widgets/hooks", 200, json!({ "values": [other, { "uuid": "{a1}", "url": hook.url }] }));
    m.on("PUT", "/repositories/acme/widgets/hooks/%7Ba1%7D", 200, json!({ "uuid": "{a1}", "url": hook.url }));
    assert_eq!(c.ensure_hook(&repo(), &hook).await.unwrap(), "{a1}");
    assert_eq!(m.take().iter().map(|s| s.method.as_str()).collect::<Vec<_>>(), ["GET", "PUT"]);

    m.on("DELETE", "/repositories/acme/widgets/hooks/%7Ba1%7D", 204, Value::Null);
    c.remove_hook(&repo(), "{a1}").await.unwrap();
    // Gone already: fine.
    m.routes.lock().unwrap().clear();
    c.remove_hook(&repo(), "{a1}").await.unwrap();
}

#[tokio::test]
async fn checks_post_build_statuses_by_key() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    let path = format!("/repositories/acme/widgets/commit/{FULL}/statuses/build");
    m.on("POST", &path, 201, json!({}));
    for (state, want) in [(CommitState::Pending, "INPROGRESS"), (CommitState::Success, "SUCCESSFUL"), (CommitState::Failure, "FAILED"), (CommitState::Error, "FAILED")] {
        let s = CommitStatus { context: "roll/test".into(), state, description: "3 passed".into(), target_url: Some("https://roll.sh/r/1".into()) };
        c.set_status(&repo(), FULL, &s).await.unwrap();
        assert_eq!(m.take()[0].body, json!({ "key": "roll/test", "name": "roll/test", "state": want, "description": "3 passed", "url": "https://roll.sh/r/1" }));
    }
}

// ── bounds and errors ──

#[tokio::test]
async fn answers_sort_by_what_the_caller_does_next() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    let at = "/repositories/acme/widgets";
    let error = |msg: &str| serde_json::to_vec(&json!({ "type": "error", "error": { "message": msg } })).unwrap();
    let reply = |status: u16, headers: Vec<(&'static str, String)>, body: Vec<u8>| Reply { status, headers, body };
    let cases = [
        reply(401, vec![], error("Token is invalid, expired, or not supported for this endpoint.")),
        reply(404, vec![], b"<html>Repository not found</html>".to_vec()),
        reply(429, vec![("retry-after", "30".into())], error("Rate limit for this resource has been exceeded")),
        reply(400, vec![], error("Bad request")),
        reply(503, vec![], b"".to_vec()),
        reply(410, vec![], error("CHANGE-3071 - Functionality has been deprecated")),
    ];
    for r in cases {
        let status = r.status;
        m.reply("GET", at, r);
        let e = c.repository(&repo()).await.unwrap_err();
        match status {
            401 => assert!(matches!(e, ForgeError::Unauthorized)),
            404 => assert!(matches!(e, ForgeError::NotFound)),
            429 => assert!(matches!(e, ForgeError::RateLimited { retry_after: Some(d) } if d.as_secs() == 30)),
            400 => assert!(matches!(&e, ForgeError::Refused { status: 400, message } if message == "Bad request")),
            503 => assert!(matches!(e, ForgeError::Transient(_))),
            _ => assert!(matches!(e, ForgeError::Refused { status: 410, .. })),
        }
        assert!(!format!("{e} {e:?}").contains("ATCTT3xFfGN0-access"));
    }
    // Nothing listening: a network error, worth retrying.
    let gone = Client::with_api(reqwest::Client::new(), "http://127.0.0.1:9/2.0", "acme", access_token()).unwrap();
    assert!(gone.repository(&repo()).await.unwrap_err().retryable());
    assert!(matches!(c.repository(&RepoPath("acme".into())).await, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn bodies_pages_and_links_are_bounded() {
    let m = Mock::start().await;
    let c = m.client(access_token());
    m.reply("GET", "/repositories/acme/widgets", Reply { status: 200, headers: vec![], body: vec![b' '; MAX_BODY + 1] });
    assert!(matches!(c.repository(&repo()).await, Err(ForgeError::Invalid(_))));
    m.take();

    // More rows than a page holds: the first MAX_PAGE. A next link to another host isn't followed.
    let rows: Vec<Value> = (0..150).map(|i| repository(&format!("acme/r{i}"), &format!("{{{i}}}"))).collect();
    m.on("GET", "/repositories/acme", 200, json!({ "values": rows, "next": "https://evil.example/2.0/repositories/acme?page=2" }));
    let page = c.repositories(PageRequest::default()).await.unwrap();
    assert_eq!((page.items.len(), page.next), (code_forge::MAX_PAGE, None));
    assert_eq!(m.take()[0].q("pagelen"), ["100"]);
    // Nor is the same host under another path, or a cursor a caller made up.
    m.on("GET", "/repositories/acme", 200, json!({ "values": [], "next": m.base.replace("/2.0", "/internal") }));
    assert_eq!(c.repositories(PageRequest::default()).await.unwrap().next, None);
    for cursor in ["https://evil.example/2.0/repositories/acme?page=2", "file:///etc/passwd"] {
        let r = c.repositories(PageRequest { cursor: Some(cursor.into()), ..Default::default() }).await;
        assert!(matches!(r, Err(ForgeError::Invalid(_))), "{cursor}");
    }
    assert_eq!(m.take().len(), 1);
}

// ── webhooks ──

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/bitbucket/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn headers(key: &str) -> Vec<(String, String)> {
    vec![("X-Event-Key".into(), key.into()), ("X-Request-UUID".into(), "afe4a6ae-6d8a-4e0b-9b6b-0b6f6b0e4b3c".into()), ("X-Attempt-Number".into(), "1".into())]
}

fn parse(key: &str, fixture_name: &str) -> Event {
    bitbucket::parse(&Headers(&headers(key)), &fixture(fixture_name)).unwrap()
}

#[test]
fn deliveries_are_verified_by_their_signature() {
    // The test vector on Atlassian's "Manage webhooks" page.
    let body = b"Hello World!";
    let sig = "sha256=a4771c39fbe90f317c7824e83ddef3caae9cb3d976c214ace1f2937e133263c9";
    assert_eq!(bitbucket::sign("It's a Secret to Everybody", body), sig);
    let h = vec![("x-hub-signature".to_string(), sig.to_string())];
    bitbucket::verify(&Headers(&h), body, "It's a Secret to Everybody").unwrap();
    assert!(bitbucket::verify(&Headers(&h), body, "another secret").is_err());
    assert!(bitbucket::verify(&Headers(&h), b"Hello World?", "It's a Secret to Everybody").is_err());
    let sha1 = vec![("X-Hub-Signature".to_string(), "sha1=0123".to_string())];
    assert!(bitbucket::verify(&Headers(&sha1), body, "It's a Secret to Everybody").is_err());
    assert!(bitbucket::verify(&Headers(&[]), body, "It's a Secret to Everybody").is_err());
    assert_eq!(bitbucket::delivery_id(&Headers(&headers("repo:push")), b"").as_deref(), Some("afe4a6ae-6d8a-4e0b-9b6b-0b6f6b0e4b3c"));
}

#[test]
fn a_push_is_one_event_per_ref() {
    let all = bitbucket::parse_all(&Headers(&headers("repo:push")), &fixture("push")).unwrap();
    let pushes: Vec<&PushDraft> = all.iter().map(|e| match e { Event::Push(p) => p, other => panic!("{other:?}") }).collect();
    let [main, tag, deleted] = &pushes[..] else { panic!() };
    assert_eq!(main.ref_name, "refs/heads/main");
    assert_eq!(main.before.as_deref(), Some("1e65c05c1d5171631d92438a13901ca7dae9618c"));
    assert_eq!(main.after.as_deref(), Some("709d658dc5b6d6afcd46049c2f332ee3f515a67d"));
    assert!(main.forced && !main.default_branch);
    assert_eq!(main.sender.as_deref(), Some("{d301aafa-d676-4ee0-88be-962be7417567}"));
    let c = &main.commits[0];
    assert_eq!((c.author_name.as_deref(), c.author_email.as_deref(), c.timestamp.as_deref()), (Some("Ada Lovelace"), Some("ada@example.com"), Some("2015-06-09T03:34:49+00:00")));
    assert_eq!((tag.ref_name.as_str(), tag.before.as_deref()), ("refs/tags/v1.0", None));
    assert_eq!((deleted.ref_name.as_str(), deleted.after.as_deref()), ("refs/heads/old-feature", None));
    // `parse` has room for one: the first.
    assert_eq!(parse("repo:push", "push"), all[0]);
}

#[test]
fn pull_request_events_carry_its_state_now() {
    for (key, state, want) in [
        ("pullrequest:created", "OPEN", ChangeState::Open),
        ("pullrequest:updated", "OPEN", ChangeState::Open),
        ("pullrequest:fulfilled", "MERGED", ChangeState::Merged),
        ("pullrequest:rejected", "DECLINED", ChangeState::Closed),
    ] {
        let mut body: Value = serde_json::from_slice(&fixture("pullrequest")).unwrap();
        body["pullrequest"]["state"] = state.into();
        let Event::Change(d) = bitbucket::parse(&Headers(&headers(key)), &serde_json::to_vec(&body).unwrap()).unwrap() else { panic!("{key}") };
        assert_eq!((d.number, d.state, d.draft), (7, want, true), "{key}");
        assert_eq!((d.head_ref.as_str(), d.head_sha.as_str(), d.base_ref.as_str()), ("branch2", "d3022fc0ca3d", "main"));
        // From a fork: outside code, fetched from the fork.
        assert_eq!(d.fork.as_deref(), Some("grace/widgets"));
        assert_eq!(d.head_clone_url.as_deref(), Some("https://bitbucket.org/grace/widgets.git"));
        assert_eq!(d.url.as_deref(), Some("https://bitbucket.org/acme/widgets/pull-requests/7"));
    }

    let Event::Comment(c) = parse("pullrequest:comment_created", "comment") else { panic!() };
    assert_eq!((c.id.as_str(), c.on, c.body.as_str(), c.outside), ("17", Thread::Change(7), "@roll retry", true));
    assert_eq!(c.author.as_deref(), Some("{0bd36fb4-9d6e-4b54-87e1-2e05e1d2f1f9}"));
    // Atlassian's sample is an inline reply: its lines, and the comment it answers.
    assert_eq!(c.at, Some(Position { path: "path/to/file".into(), side: Side::New, line: 10, start_line: 10 }));
    assert_eq!(c.thread.as_deref(), Some("16"));
    let mut conversation: Value = serde_json::from_slice(&fixture("comment")).unwrap();
    conversation["comment"].as_object_mut().unwrap().retain(|k, _| k != "inline" && k != "parent");
    let Event::Comment(c) = bitbucket::parse(&Headers(&headers("pullrequest:comment_created")), &serde_json::to_vec(&conversation).unwrap()).unwrap() else { panic!() };
    assert_eq!((c.at, c.thread), (None, None));
    let resolved = parse("pullrequest:comment_resolved", "comment");
    assert!(matches!(resolved, Event::Resolved { change: 7, ref thread, resolved: true, .. } if thread == "17"), "{resolved:?}");

    // Approvals and requests for changes: the actor's verdict now, named after them.
    for (key, want) in [("pullrequest:approved", Verdict::Approve), ("pullrequest:changes_request_created", Verdict::RequestChanges), ("pullrequest:unapproved", Verdict::Comment)] {
        let Event::Review(r) = parse(key, "comment") else { panic!("{key}") };
        assert_eq!((r.change, r.verdict, r.outside), (7, want, true), "{key}");
        assert_eq!(r.id, format!("verdict:{}", r.author.clone().unwrap()));
    }
}

#[test]
fn repository_events_and_everything_else() {
    assert_eq!(parse("repo:updated", "repo_updated"), Event::Repository(RepositoryChange::Renamed { path: "teamawesome/repository".into() }));
    let mut only_description: Value = serde_json::from_slice(&fixture("repo_updated")).unwrap();
    only_description["changes"].as_object_mut().unwrap().remove("full_name");
    let e = bitbucket::parse(&Headers(&headers("repo:updated")), &serde_json::to_vec(&only_description).unwrap()).unwrap();
    assert_eq!(e, Event::Ignored("repo:updated".into()));
    assert_eq!(parse("repo:transfer", "repo_updated"), Event::Repository(RepositoryChange::Renamed { path: "teamawesome/repository".into() }));
    assert_eq!(parse("repo:deleted", "repo_deleted"), Event::Repository(RepositoryChange::Deleted));

    // The issue tracker is gone (2026-08-20), and roll doesn't subscribe to these.
    for key in ["issue:created", "repo:commit_status_updated"] {
        assert_eq!(parse(key, "comment"), Event::Ignored(key.into()));
    }
    assert!(matches!(bitbucket::parse(&Headers(&[]), b"{}"), Err(ForgeError::Invalid(_))));
    assert!(matches!(bitbucket::parse(&Headers(&headers("pullrequest:created")), b"{}"), Err(ForgeError::Invalid(_))));
    assert!(matches!(bitbucket::parse(&Headers(&headers("repo:push")), b"not json"), Err(ForgeError::Invalid(_))));
}
