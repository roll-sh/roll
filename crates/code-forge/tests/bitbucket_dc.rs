//! The Bitbucket Data Center client against a mock server (under a context path, as many
//! installations are), with requests and answers shaped as Atlassian's REST reference for 8.19 and
//! 9.4 gives them, and its webhooks against the samples on Atlassian's "Event payload" page
//! (`fixtures/bitbucket-dc/README.md` says which).

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use code_forge::bitbucket_dc::{self, Client, HOOK_EVENTS};
use code_forge::body::Body as B;
use code_forge::event::RepositoryChange;
use code_forge::{
    ChangeState, CommitState, CommitStatus, Event, Forge, ForgeError, Headers, HookSpec, HostKind, NewChange, PageRequest, Position, PushDraft, RepoPath, Secret,
    Side, Thread, Verdict, MAX_BODY,
};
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
    xsrf: String,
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

/// Answers by method and path; a path answered with several replies gives them in turn, the last
/// one for good.
type Routes = Arc<Mutex<HashMap<(String, String), Vec<Reply>>>>;

#[derive(Clone, Default)]
struct Mock {
    routes: Routes,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The server's web address: `http://127.0.0.1:<port>/bitbucket`.
    web: String,
}

const TOKEN: &str = "BBDC-MDM0MjM5NDc2MDxxxxsecret";
const REST: &str = "/bitbucket/rest/api/latest";
const REPO: &str = "/bitbucket/rest/api/latest/projects/PROJ/repos/widgets";

impl Mock {
    async fn start() -> Mock {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = Mock { web: format!("http://{}/bitbucket", listener.local_addr().unwrap()), ..Mock::default() };
        let app = axum::Router::new().fallback(handle).with_state(mock.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        mock
    }

    fn on(&self, method: &str, path: &str, status: u16, body: Value) {
        self.reply(method, path, vec![Reply { status, headers: vec![], body: serde_json::to_vec(&body).unwrap() }]);
    }

    fn reply(&self, method: &str, path: &str, replies: Vec<Reply>) {
        self.routes.lock().unwrap().insert((method.into(), path.into()), replies);
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    fn client(&self, username: Option<&str>) -> Client {
        Client::new(reqwest::Client::new(), &self.web, Secret::new(TOKEN), username.map(str::to_owned)).unwrap()
    }
}

async fn handle(State(m): State<Mock>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let query = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    m.seen.lock().unwrap().push(Seen {
        method: method.to_string(),
        path: uri.path().to_owned(),
        query,
        auth: h("authorization"),
        xsrf: h("x-atlassian-token"),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let reply = {
        let mut routes = m.routes.lock().unwrap();
        // A route for `path?name=value` answers a request carrying that pair, before `path`'s.
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
        let key = pairs
            .iter()
            .map(|(k, v)| (method.to_string(), format!("{}?{k}={v}", uri.path())))
            .find(|k| routes.contains_key(k))
            .unwrap_or((method.to_string(), uri.path().to_owned()));
        routes.get_mut(&key).map(|r| if r.len() > 1 { r.remove(0) } else { r[0].clone() })
    };
    match reply {
        Some(r) => {
            let mut res = (StatusCode::from_u16(r.status).unwrap(), r.body).into_response();
            for (k, v) in r.headers {
                res.headers_mut().insert(k, v.parse().unwrap());
            }
            res
        }
        None => (StatusCode::NOT_FOUND, r#"{"errors":[{"context":null,"message":"Repository PROJ/widgets does not exist.","exceptionName":"com.atlassian.bitbucket.repository.NoSuchRepositoryException"}]}"#)
            .into_response(),
    }
}

fn page(values: Vec<Value>, last: bool, next: Option<u64>) -> Value {
    let mut p = json!({ "size": values.len(), "limit": 25, "start": 0, "isLastPage": last, "values": values });
    if let Some(n) = next {
        p["nextPageStart"] = json!(n);
    }
    p
}

fn repository(m: &Mock, key: &str, slug: &str, id: u64) -> Value {
    let host = m.web.trim_start_matches("http://");
    json!({
        "slug": slug, "id": id, "name": slug, "hierarchyId": "e3c939f9ef4a7fae272e", "scmId": "git", "state": "AVAILABLE",
        "statusMessage": "Available", "forkable": true,
        "project": { "key": key, "id": 1, "name": "Project", "public": false, "type": "NORMAL" },
        "public": false, "archived": false,
        "links": {
            "clone": [
                { "href": format!("ssh://git@{host}:7999/{}/{slug}.git", key.to_lowercase()), "name": "ssh" },
                { "href": format!("http://admin@{host}/scm/{}/{slug}.git", key.to_lowercase()), "name": "http" }
            ],
            "self": [{ "href": format!("{}/projects/{key}/repos/{slug}/browse", m.web) }]
        }
    })
}

fn user(name: &str, id: u64) -> Value {
    json!({ "name": name, "emailAddress": format!("{name}@example.com"), "id": id, "displayName": name, "active": true, "slug": name, "type": "NORMAL" })
}

fn pull_request(m: &Mock, id: u64, state: &str, from: (&str, &str, u64), updated: i64) -> Value {
    json!({
        "id": id, "version": 3, "title": format!("PR {id}"), "description": "Why", "state": state, "open": state == "OPEN", "closed": state != "OPEN",
        "draft": false, "createdDate": updated - 1000, "updatedDate": updated,
        "fromRef": { "id": format!("refs/heads/topic-{id}"), "displayId": format!("topic-{id}"), "latestCommit": FULL, "repository": repository(m, from.0, from.1, from.2) },
        "toRef": { "id": "refs/heads/main", "displayId": "main", "latestCommit": BASE, "repository": repository(m, "PROJ", "widgets", 84) },
        "locked": false,
        "author": { "user": user("ada", 1), "role": "AUTHOR", "approved": false, "status": "UNAPPROVED" },
        "reviewers": [{ "user": user("grace", 2), "role": "REVIEWER", "approved": true, "status": "APPROVED", "lastReviewedCommit": FULL }],
        "participants": [
            { "user": user("linus", 3), "role": "PARTICIPANT", "approved": false, "status": "NEEDS_WORK", "lastReviewedCommit": BASE },
            { "user": user("ken", 4), "role": "PARTICIPANT", "approved": false, "status": "UNAPPROVED" }
        ],
        "links": { "self": [{ "href": format!("{}/projects/PROJ/repos/widgets/pull-requests/{id}", m.web) }] }
    })
}

const FULL: &str = "ef8755f06ee4b28c96a847a95cb8ec8ed6ddd1ca";
const BASE: &str = "178864a7d521b6f5e720b386b2c2b0ef8563e0dc";

fn repo() -> RepoPath {
    RepoPath("PROJ/widgets".into())
}

// ── repositories and credentials ──

#[tokio::test]
async fn a_repository_is_read_by_path_or_id_and_listed() {
    let m = Mock::start().await;
    let c = m.client(None);
    m.on("GET", REPO, 200, repository(&m, "PROJ", "widgets", 84));
    m.on("GET", &format!("{REPO}/default-branch"), 200, json!({ "id": "refs/heads/main", "displayId": "main", "type": "BRANCH" }));
    m.on("GET", &format!("{REST}/repos"), 200, page(vec![repository(&m, "PROJ", "widgets", 84)], true, None));

    let r = c.repository(&repo()).await.unwrap();
    assert_eq!((r.id.as_str(), r.path.as_str(), r.default_branch.as_deref(), r.private, r.can_push), ("84", "PROJ/widgets", Some("main"), true, Some(true)));
    // Under the context path; the clone link without the account it was read as.
    assert_eq!(r.clone_url, format!("{}/scm/proj/widgets.git", m.web));
    assert_eq!(r.web_url, format!("{}/projects/PROJ/repos/widgets", m.web));
    let seen = m.take();
    assert!(seen.iter().all(|s| s.auth == format!("Bearer {TOKEN}") && s.xsrf == "no-check"), "{seen:?}");
    let own = seen.iter().find(|s| s.path == format!("{REST}/repos")).unwrap();
    assert_eq!((own.q("projectkey"), own.q("name"), own.q("permission")), (vec!["PROJ"], vec!["widgets"], vec!["REPO_WRITE"]));

    // By its id (a rename or a move keeps it): looked for among what the token reads.
    m.on("GET", &format!("{REST}/repos"), 200, page(vec![repository(&m, "PROJ", "other", 7), repository(&m, "PROJ", "widgets", 84)], true, None));
    assert_eq!(c.repository(&RepoPath("84".into())).await.unwrap().path.as_str(), "PROJ/widgets");
    assert!(matches!(c.repository(&RepoPath("85".into())).await, Err(ForgeError::NotFound)), "read to its end and not there: gone");
    // An archived repository is left out of the list unless it's asked for: archived, not gone.
    let mut old = repository(&m, "PROJ", "old", 86);
    old["archived"] = json!(true);
    m.on("GET", &format!("{REST}/repos?archived=ALL"), 200, page(vec![repository(&m, "PROJ", "widgets", 84), old.clone()], true, None));
    m.on("GET", &format!("{REST}/projects/PROJ/repos/old"), 200, old);
    m.on("GET", &format!("{REST}/projects/PROJ/repos/old/default-branch"), 200, json!({ "id": "refs/heads/main" }));
    let r = c.repository(&RepoPath("86".into())).await.unwrap();
    assert_eq!((r.path.as_str(), r.archived), ("PROJ/old", true));
    m.routes.lock().unwrap().remove(&("GET".to_string(), format!("{REST}/repos?archived=ALL")));
    // Across pages it can't say, which isn't "gone": a repository can move between pages read.
    m.reply("GET", &format!("{REST}/repos"), vec![
        Reply { status: 200, headers: vec![], body: serde_json::to_vec(&page(vec![repository(&m, "PROJ", "other", 7)], false, Some(1))).unwrap() },
        Reply { status: 200, headers: vec![], body: serde_json::to_vec(&page(vec![repository(&m, "PROJ", "more", 8)], true, None)).unwrap() },
    ]);
    assert!(matches!(c.repository(&RepoPath("85".into())).await, Err(ForgeError::Unsupported { .. })));
    // Nor past what roll reads.
    let full = |k: u64| Reply { status: 200, headers: vec![], body: serde_json::to_vec(&page((0..100).map(|i| repository(&m, "PROJ", &format!("r{i}"), 1000 + i)).collect(), false, Some((k + 1) * 100))).unwrap() };
    m.reply("GET", &format!("{REST}/repos"), (0..30).map(full).collect());
    assert!(matches!(c.repository(&RepoPath("85".into())).await, Err(ForgeError::Unsupported { .. })));
    m.take();

    // The picker: what the token reads, by name, a page at a time; a personal repository's key.
    let mut mine = repository(&m, "~ADA", "notes", 9);
    mine["links"]["clone"] = json!([{ "href": "https://elsewhere.example/scm/~ada/notes.git", "name": "http" }]);
    m.on("GET", &format!("{REST}/repos"), 200, page(vec![mine], false, Some(25)));
    let p = c.repositories(PageRequest { cursor: None, limit: 500, search: Some("notes".into()) }).await.unwrap();
    assert_eq!((p.items[0].path.as_str(), p.next.as_deref()), ("~ADA/notes", Some("25")));
    // A link off the server is never taken: the clone URL is made from the base.
    assert_eq!(p.items[0].clone_url, format!("{}/scm/~ada/notes.git", m.web));
    let s = &m.take()[0];
    assert_eq!((s.q("permission"), s.q("name"), s.q("start"), s.q("limit")), (vec!["REPO_READ"], vec!["notes"], vec!["0"], vec!["100"]));
    c.repositories(PageRequest { cursor: p.next, ..Default::default() }).await.unwrap();
    assert_eq!(m.take()[0].q("start"), ["25"]);
    for bad in ["PROJ", "PROJ/a/b", "/widgets"] {
        assert!(matches!(c.repository(&RepoPath(bad.into())).await, Err(ForgeError::Invalid(_))), "{bad}");
    }
}

#[tokio::test]
async fn who_the_token_is_and_how_git_signs_in() {
    let m = Mock::start().await;
    let props = |name: &str, id: Option<&str>| {
        let mut headers = vec![("x-ausername", name.to_string())];
        if let Some(id) = id {
            headers.push(("x-auserid", id.to_string()));
        }
        vec![Reply { status: 200, headers, body: br#"{"version":"9.4.3","buildNumber":"9004003","displayName":"Bitbucket"}"#.to_vec() }]
    };
    m.reply("GET", &format!("{REST}/application-properties"), props("roll%2Bbot", Some("42")));
    m.on("GET", &format!("{REST}/users"), 200, page(vec![user("roll+bot-2", 43), json!({ "name": "roll+bot", "id": 42, "slug": "roll_bot", "active": true })], true, None));
    let c = m.client(None);
    let me = c.whoami().await.unwrap();
    assert_eq!((me.name.as_str(), me.id.as_deref()), ("roll+bot", Some("42")));
    assert_eq!(m.take().iter().find(|s| s.path.ends_with("/users")).unwrap().q("filter"), ["roll+bot"]);
    // A person's token signs git in as them; their name, given or as the server says.
    assert_eq!(c.git_credentials(&repo()).await.unwrap().unwrap().username, "roll+bot");
    assert!(m.take().is_empty(), "asked once per connection");
    let git = m.client(Some("ada")).git_credentials(&repo()).await.unwrap().unwrap();
    assert_eq!((git.username.as_str(), git.password.expose()), ("ada", TOKEN));

    // A project's or a repository's token: its own account, `x-token-auth` for git.
    m.reply("GET", &format!("{REST}/application-properties"), props("access-token-user%2F2%2F236", Some("236")));
    m.on("GET", &format!("{REST}/users"), 200, page(vec![], true, None));
    let c = m.client(None);
    assert_eq!(c.whoami().await.unwrap().name, "access-token-user/2/236");
    assert_eq!(c.git_credentials(&repo()).await.unwrap().unwrap().username, "x-token-auth");
    // It has no slug: its verdicts can't be set.
    assert!(matches!(c.set_verdict(&repo(), 1, FULL, Verdict::Approve, &B::new(), &[]).await, Err(ForgeError::Unsupported { .. })));

    // A server that names no one: unknown, and git falls back to the token's own username.
    m.reply("GET", &format!("{REST}/application-properties"), props("x", None));
    let c = m.client(None);
    assert!(matches!(c.whoami().await, Err(ForgeError::Unsupported { .. })));
    assert_eq!(c.git_credentials(&repo()).await.unwrap().unwrap().username, "x-token-auth");
    for shown in [format!("{git:?}"), format!("{c:?}")] {
        assert!(!shown.contains(TOKEN), "{shown}");
    }
}

#[tokio::test]
async fn protection_and_push_rights() {
    let m = Mock::start().await;
    let c = m.client(None);
    let restrictions = "/bitbucket/rest/branch-permissions/latest/projects/PROJ/repos/widgets/restrictions";
    let rule = |kind: &str, matcher: &str, id: &str| json!({ "id": 1, "type": kind, "matcher": { "id": id, "displayId": id, "type": { "id": matcher, "name": matcher } }, "users": [], "groups": [] });
    m.on("GET", restrictions, 200, page(vec![
        rule("read-only", "PATTERN", "release/*"),
        rule("pull-request-only", "BRANCH", "refs/heads/main"),
        rule("no-deletes", "ANY_REF", ""),
        rule("fast-forward-only", "PATTERN", "*"),
    ], true, None));
    assert_eq!(c.branch_protected(&repo(), "release/2.0").await.unwrap(), Some(true));
    assert_eq!(c.branch_protected(&repo(), "main").await.unwrap(), Some(true));
    // Rules that let anyone push don't protect a branch.
    assert_eq!(c.branch_protected(&repo(), "topic").await.unwrap(), Some(false));
    // A rule on the branching model, which no REST call reads: unknown, not unprotected.
    m.on("GET", restrictions, 200, page(vec![rule("read-only", "MODEL_BRANCH", "production")], true, None));
    assert_eq!(c.branch_protected(&repo(), "topic").await.unwrap(), None);
    // A list that doesn't prove it's whole proves nothing unprotected.
    m.on("GET", restrictions, 200, json!({ "values": [rule("no-deletes", "ANY_REF", "")], "isLastPage": false }));
    assert_eq!(c.branch_protected(&repo(), "topic").await.unwrap(), None);
    // Without repository admin the server won't say (401 naming a missing permission).
    m.reply("GET", restrictions, vec![Reply { status: 401, headers: vec![("x-auserid", "42".into())], body: br#"{"errors":[{"message":"You are not permitted to access this resource","exceptionName":"com.atlassian.bitbucket.AuthorisationException"}]}"#.to_vec() }]);
    assert_eq!(c.branch_protected(&repo(), "main").await.unwrap(), None);
    m.take();

    // Who can push: the users holding REPO_WRITE on the repository, however they got it.
    let users = format!("{REST}/users");
    m.on("GET", &users, 200, page(vec![user("ada-lovelace", 9), user("Ada", 1)], true, None));
    assert!(c.can_push(&repo(), "ada").await.unwrap());
    let s = &m.take()[0];
    assert_eq!(
        (s.q("filter"), s.q("permission.1"), s.q("permission.1.projectKey"), s.q("permission.1.repositorySlug")),
        (vec!["ada"], vec!["REPO_WRITE"], vec!["PROJ"], vec!["widgets"])
    );
    // Only an exact login counts, and only an active account.
    m.on("GET", &users, 200, page(vec![user("ada-lovelace", 9)], true, None));
    assert!(!c.can_push(&repo(), "ada").await.unwrap());
    m.on("GET", &users, 200, page(vec![json!({ "name": "ada", "id": 1, "active": false })], true, None));
    assert!(!c.can_push(&repo(), "ada").await.unwrap());
    // "No" comes only from one page the server says is the last: past it, the answer is unknown.
    m.on("GET", &users, 200, page(vec![user("ada-lovelace", 9)], false, Some(100)));
    assert!(matches!(c.can_push(&repo(), "ada").await, Err(ForgeError::TooMany(_))));
    // A server that can't answer is an error: the caller treats the author as outside.
    m.on("GET", &users, 500, json!({}));
    assert!(c.can_push(&repo(), "ada").await.is_err());
    assert!(matches!(c.can_push(&repo(), "ada\nx").await, Err(ForgeError::Invalid(_))));
}

// ── pull requests ──

#[tokio::test]
async fn pull_requests_since_a_time_and_forks_fetched_from_the_target() {
    let m = Mock::start().await;
    let c = m.client(None);
    let list = format!("{REPO}/pull-requests");
    let since = "2026-12-01T10:00:00Z";
    let at = chrono::DateTime::parse_from_rfc3339(since).unwrap().timestamp_millis();
    m.on("GET", &list, 200, page(vec![
        pull_request(&m, 3, "OPEN", ("~GRACE", "widgets", 90), at + 5),
        pull_request(&m, 2, "MERGED", ("PROJ", "widgets", 84), at),
        pull_request(&m, 1, "DECLINED", ("PROJ", "widgets", 84), at - 1),
    ], false, Some(3)));
    let p = c.changes(&repo(), Some(since), PageRequest::default()).await.unwrap();
    let s = &m.take()[0];
    assert_eq!((s.q("state"), s.q("order"), s.q("limit")), (vec!["ALL"], vec!["NEWEST"], vec!["100"]));
    // Newest update first: the first one older than the look ends the walk.
    assert_eq!((p.items.iter().map(|d| d.number).collect::<Vec<_>>(), p.next), (vec![3, 2], None));
    let [fork, merged] = &p.items[..] else { panic!() };
    assert_eq!((fork.fork.as_deref(), fork.outside, fork.head_clone_url.as_deref()), (Some("~GRACE/widgets"), false, None));
    assert_eq!((fork.head_ref.as_str(), fork.head_sha.as_str(), fork.base_ref.as_str(), fork.base_sha.as_str()), ("topic-3", FULL, "main", BASE));
    assert_eq!((fork.author.as_deref(), fork.url.clone()), (Some("ada"), Some(format!("{}/projects/PROJ/repos/widgets/pull-requests/3", m.web))));
    assert_eq!((merged.state, merged.fork.as_deref()), (ChangeState::Merged, None));
    // A fork's head is on the target repository: fetched from there, never from the fork.
    assert_eq!(HostKind::BitbucketDc.change_head_ref(3).as_deref(), Some("refs/pull-requests/3/from"));

    // An order the server doesn't keep by update (it may be by creation): nothing older than the
    // look is taken, but the walk reads on, and stays wary on the next page.
    m.on("GET", &list, 200, page(vec![
        pull_request(&m, 3, "OPEN", ("PROJ", "widgets", 84), at + 5),
        pull_request(&m, 2, "DECLINED", ("PROJ", "widgets", 84), at - 1),
        pull_request(&m, 1, "MERGED", ("PROJ", "widgets", 84), at + 9),
    ], false, Some(3)));
    let p = c.changes(&repo(), Some(since), PageRequest::default()).await.unwrap();
    assert_eq!((p.items.iter().map(|d| d.number).collect::<Vec<_>>(), p.next.as_deref()), (vec![3, 1], Some("3@unordered")));
    m.on("GET", &list, 200, page(vec![pull_request(&m, 9, "OPEN", ("PROJ", "widgets", 84), at - 5)], false, Some(4)));
    let p = c.changes(&repo(), Some(since), PageRequest { cursor: p.next, ..Default::default() }).await.unwrap();
    assert_eq!((p.items.len(), p.next.as_deref()), (0, Some("4@unordered")));
    // In order across pages: the page's last update rides in the cursor, and a next page that
    // starts newer than it isn't in update order.
    m.on("GET", &list, 200, page(vec![pull_request(&m, 3, "OPEN", ("PROJ", "widgets", 84), at + 5)], false, Some(1)));
    let p = c.changes(&repo(), Some(since), PageRequest::default()).await.unwrap();
    assert_eq!(p.next, Some(format!("1@{}", at + 5)));
    m.on("GET", &list, 200, page(vec![pull_request(&m, 2, "OPEN", ("PROJ", "widgets", 84), at + 7), pull_request(&m, 1, "OPEN", ("PROJ", "widgets", 84), at - 1)], false, Some(3)));
    let p = c.changes(&repo(), Some(since), PageRequest { cursor: p.next, ..Default::default() }).await.unwrap();
    assert_eq!((p.items.len(), p.next.as_deref()), (1, Some("3@unordered")));
    m.take();

    // First sight: open ones, every page.
    m.on("GET", &list, 200, page(vec![pull_request(&m, 3, "OPEN", ("PROJ", "widgets", 84), at)], false, Some(1)));
    let p = c.changes(&repo(), None, PageRequest { cursor: None, limit: 1, search: None }).await.unwrap();
    assert_eq!(p.next.as_deref(), Some("1"));
    assert_eq!(m.take()[0].q("state"), ["OPEN"]);
    // A pull request whose source repository is gone is outside code.
    let mut gone = pull_request(&m, 4, "OPEN", ("PROJ", "widgets", 84), at);
    gone["fromRef"].as_object_mut().unwrap().remove("repository");
    m.on("GET", &format!("{list}/4"), 200, gone);
    assert!(c.change(&repo(), 4).await.unwrap().outside);
    assert!(matches!(c.changes(&repo(), Some("yesterday"), PageRequest::default()).await, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn pull_requests_are_opened_once_declined_and_commented_on() {
    let m = Mock::start().await;
    let c = m.client(None);
    let list = format!("{REPO}/pull-requests");
    let pr = |state: &str| pull_request(&m, 9, state, ("PROJ", "widgets", 84), 1_700_000_000_000);

    // Opened once: a retry finds the one already open.
    m.on("GET", &list, 200, page(vec![], true, None));
    m.on("POST", &list, 201, pr("OPEN"));
    let new = NewChange { title: "Fix".into(), body: B::new().roll("Why"), head: "fix".into(), base: "main".into(), draft: true };
    assert_eq!(c.open_change(&repo(), &new).await.unwrap().number, 9);
    let seen = m.take();
    assert_eq!((seen[0].q("at"), seen[0].q("direction"), seen[0].q("state")), (vec!["refs/heads/fix"], vec!["OUTGOING"], vec!["OPEN"]));
    let side = |b: &str| json!({ "id": format!("refs/heads/{b}"), "repository": { "slug": "widgets", "project": { "key": "PROJ" } } });
    assert_eq!(seen[1].body, json!({ "title": "Fix", "description": B::new().roll("Why").render(HostKind::BitbucketDc), "draft": true, "fromRef": side("fix"), "toRef": side("main") }));
    let mut open = pr("OPEN");
    open["fromRef"]["id"] = json!("refs/heads/fix");
    m.on("GET", &list, 200, page(vec![open], true, None));
    assert_eq!(c.open_change(&repo(), &new).await.unwrap().number, 9);
    assert!(m.take().iter().all(|s| s.method == "GET"));

    // Declined at the version read; one declined already is done.
    m.on("GET", &format!("{list}/9"), 200, pr("OPEN"));
    m.on("POST", &format!("{list}/9/decline"), 200, pr("DECLINED"));
    c.close_change(&repo(), 9).await.unwrap();
    assert_eq!(m.take()[1].q("version"), ["3"]);
    m.on("GET", &format!("{list}/9"), 200, pr("DECLINED"));
    c.close_change(&repo(), 9).await.unwrap();
    assert!(m.take().iter().all(|s| s.method == "GET"));

    // Comments, and an edit at the comment's version, read again once if it moved in between.
    let comments = format!("{list}/9/comments");
    m.on("POST", &comments, 201, json!({ "id": 17, "version": 0, "text": "hi" }));
    assert_eq!(c.comment(&repo(), Thread::Change(9), &B::new().roll("hi").prose("@ada, @\"Ada Lovelace\"")).await.unwrap(), "17");
    let sent = m.take()[0].body["text"].as_str().unwrap().to_owned();
    assert!(sent.contains("hi\n\n@") && !sent.contains("@ada") && !sent.contains("@\"Ada"), "nobody is pinged: {sent:?}");
    let conflict = Reply { status: 409, headers: vec![], body: br#"{"errors":[{"message":"stale","exceptionName":"com.atlassian.bitbucket.comment.CommentOutOfDateException"}]}"#.to_vec() };
    m.reply("GET", &format!("{comments}/17"), vec![
        Reply { status: 200, headers: vec![], body: br#"{"id":17,"version":0}"#.to_vec() },
        Reply { status: 200, headers: vec![], body: br#"{"id":17,"version":1}"#.to_vec() },
    ]);
    m.reply("PUT", &format!("{comments}/17"), vec![conflict, Reply { status: 200, headers: vec![], body: br#"{"id":17,"version":2}"#.to_vec() }]);
    c.edit_comment(&repo(), Thread::Change(9), "17", &B::new().roll("bye")).await.unwrap();
    let puts: Vec<Value> = m.take().into_iter().filter(|s| s.method == "PUT").map(|s| s.body).collect();
    assert_eq!(puts, [json!({ "text": B::new().roll("bye").render(HostKind::BitbucketDc), "version": 0 }), json!({ "text": B::new().roll("bye").render(HostKind::BitbucketDc), "version": 1 })]);

    // A line comment, anchored as the pull request's diff has the line.
    let diff = format!("{list}/9/diff/src/app.rs");
    m.on("GET", &diff, 200, json!({ "fromHash": BASE, "toHash": FULL, "contextLines": 10, "diffs": [{ "hunks": [{ "segments": [
        { "type": "CONTEXT", "lines": [{ "source": 3, "destination": 3, "line": "a" }] },
        { "type": "REMOVED", "lines": [{ "source": 4, "destination": 4, "line": "b" }] },
        { "type": "ADDED", "lines": [{ "source": 5, "destination": 4, "line": "c" }] }
    ]}]}]}));
    m.on("POST", &comments, 201, json!({ "id": 21, "version": 0 }));
    let at = |side, line| Position { path: "src/app.rs".into(), side, line, start_line: line };
    assert_eq!(c.start_thread(&repo(), 9, FULL, &at(Side::Old, 4), &B::new().roll("gone?")).await.unwrap(), "21");
    c.start_thread(&repo(), 9, FULL, &at(Side::New, 3), &B::new().roll("ctx")).await.unwrap();
    let seen = m.take();
    assert_eq!(seen[0].q("withComments"), ["false"]);
    assert_eq!(seen[1].body["anchor"], json!({ "diffType": "EFFECTIVE", "path": "src/app.rs", "line": 4, "lineType": "REMOVED", "fileType": "FROM", "fromHash": BASE, "toHash": FULL }));
    assert_eq!((seen[3].body["anchor"]["lineType"].clone(), seen[3].body["anchor"]["fileType"].clone()), (json!("CONTEXT"), json!("TO")));
    // A line the diff doesn't show, or a head roll didn't review, is refused before anything is posted.
    assert!(matches!(c.start_thread(&repo(), 9, FULL, &at(Side::New, 40), &B::new().roll("x")).await, Err(ForgeError::Refused { status: 422, .. })));
    let moved = "0000000000000000000000000000000000000001";
    assert!(matches!(c.start_thread(&repo(), 9, moved, &at(Side::New, 4), &B::new().roll("x")).await, Err(ForgeError::Refused { status: 409, .. })));
    assert!(m.take().iter().all(|s| s.method == "GET"));
    let climbing = Position { path: "src/../../../../users".into(), side: Side::New, line: 4, start_line: 4 };
    assert!(matches!(c.start_thread(&repo(), 9, FULL, &climbing, &B::new().roll("x")).await, Err(ForgeError::Invalid(_))));
    assert!(m.take().is_empty(), "nothing requested");

    // A reply names its parent; resolving sets the thread's state at its version.
    c.reply(&repo(), 9, "21", &B::new().roll("yes")).await.unwrap();
    assert_eq!(m.take()[0].body["parent"], json!({ "id": 21 }));
    m.on("GET", &format!("{comments}/21"), 200, json!({ "id": 21, "version": 4, "threadResolved": false }));
    m.on("PUT", &format!("{comments}/21"), 200, json!({ "id": 21, "version": 5, "threadResolved": true }));
    c.resolve_thread(&repo(), 9, "21", true).await.unwrap();
    assert_eq!(m.take().last().unwrap().body, json!({ "threadResolved": true, "version": 4 }));
    m.on("GET", &format!("{comments}/21"), 200, json!({ "id": 21, "version": 5, "threadResolved": true }));
    m.take();
    c.resolve_thread(&repo(), 9, "21", true).await.unwrap();
    assert!(m.take().iter().all(|s| s.method == "GET"), "already resolved");

    // roll's verdict is its account's status, at the head it reviewed; taking it back holds any head.
    m.reply("GET", &format!("{REST}/application-properties"), vec![Reply { status: 200, headers: vec![("x-auserid", "42".into()), ("x-ausername", "roll".into())], body: b"{}".to_vec() }]);
    m.on("GET", &format!("{REST}/users"), 200, page(vec![json!({ "name": "roll", "id": 42, "slug": "roll-bot" })], true, None));
    let me = format!("{list}/9/participants/roll-bot");
    m.on("PUT", &me, 200, json!({ "user": user("roll", 42), "status": "APPROVED" }));
    assert!(!c.set_verdict(&repo(), 9, FULL, Verdict::Approve, &B::new().roll("ok"), &[]).await.unwrap().kept_body);
    c.set_verdict(&repo(), 9, FULL, Verdict::RequestChanges, &B::new(), &[]).await.unwrap();
    c.set_verdict(&repo(), 9, FULL, Verdict::Comment, &B::new(), &[]).await.unwrap();
    let bodies: Vec<Value> = m.take().into_iter().filter(|s| s.path == me).map(|s| s.body).collect();
    assert_eq!(bodies, [json!({ "status": "APPROVED", "lastReviewedCommit": FULL }), json!({ "status": "NEEDS_WORK", "lastReviewedCommit": FULL }), json!({ "status": "UNAPPROVED" })]);

    // Everyone's verdict now: the author's never, someone who never decided neither.
    m.on("GET", &format!("{list}/9"), 200, pr("OPEN"));
    let reviews = c.reviews(&repo(), 9).await.unwrap();
    let got: Vec<(String, Verdict, Option<String>)> = reviews.iter().map(|r| (r.id.clone(), r.verdict, r.head.clone())).collect();
    assert_eq!(got, [("verdict:2".to_string(), Verdict::Approve, Some(FULL.to_string())), ("verdict:3".into(), Verdict::RequestChanges, Some(BASE.into()))]);
    assert!(reviews.iter().all(|r| r.outside && r.author_id.is_some()));

    // No issues: answered before any request.
    m.take();
    assert!(matches!(c.comment(&repo(), Thread::Issue(1), &B::new().roll("x")).await, Err(ForgeError::Unsupported { .. })));
    assert!(matches!(c.issues(&repo(), None, PageRequest::default()).await, Err(ForgeError::Unsupported { .. })));
    let f = c.features();
    assert!(!f.issues && f.changes && f.hooks && f.statuses && f.listing);
    assert!(m.take().is_empty());
}

// ── hooks and statuses ──

#[tokio::test]
async fn the_hook_is_made_once_then_updated_then_removed() {
    let m = Mock::start().await;
    let c = m.client(None);
    let hooks = format!("{REPO}/webhooks");
    let hook = HookSpec { url: "https://roll.sh/v1/code/hosts/bitbucket-dc/c1".into(), secret: Secret::new("whsec") };
    let other = json!({ "id": 1, "name": "CI", "url": "https://ci.example.com/hook", "events": ["repo:refs_changed"], "active": true });
    m.on("GET", &hooks, 200, page(vec![other.clone()], true, None));
    m.on("POST", &hooks, 201, json!({ "id": 10, "name": "roll", "url": hook.url }));
    assert_eq!(c.ensure_hook(&repo(), &hook).await.unwrap(), "10");
    let made = m.take().pop().unwrap();
    assert_eq!((made.method.as_str(), made.body.clone()), ("POST", json!({ "name": "roll", "url": hook.url, "active": true, "events": HOOK_EVENTS, "configuration": { "secret": "whsec" } })));

    m.on("GET", &hooks, 200, page(vec![other, json!({ "id": 10, "url": hook.url })], true, None));
    m.on("PUT", &format!("{hooks}/10"), 200, json!({ "id": 10, "url": hook.url }));
    assert_eq!(c.ensure_hook(&repo(), &hook).await.unwrap(), "10");
    assert_eq!(m.take().iter().map(|s| s.method.as_str()).collect::<Vec<_>>(), ["GET", "PUT"]);

    m.on("DELETE", &format!("{hooks}/10"), 204, Value::Null);
    c.remove_hook(&repo(), "10").await.unwrap();
    m.routes.lock().unwrap().clear();
    c.remove_hook(&repo(), "10").await.unwrap();
}

#[tokio::test]
async fn checks_post_build_statuses_by_key() {
    let m = Mock::start().await;
    let c = m.client(None);
    let builds = format!("{REPO}/commits/{FULL}/builds");
    m.on("POST", &builds, 204, Value::Null);
    for (state, want) in [(CommitState::Pending, "INPROGRESS"), (CommitState::Success, "SUCCESSFUL"), (CommitState::Failure, "FAILED"), (CommitState::Error, "FAILED")] {
        let s = CommitStatus { context: "roll/test".into(), state, description: "3 passed".into(), target_url: Some("https://roll.sh/r/1".into()) };
        c.set_status(&repo(), FULL, &s).await.unwrap();
        assert_eq!(m.take()[0].body, json!({ "key": "roll/test", "name": "roll/test", "state": want, "description": "3 passed", "url": "https://roll.sh/r/1" }));
    }
    // The URL is required: the commit's page when roll has none.
    let s = CommitStatus { context: "roll/test".into(), state: CommitState::Success, description: String::new(), target_url: None };
    c.set_status(&repo(), FULL, &s).await.unwrap();
    assert_eq!(m.take()[0].body["url"], json!(format!("{}/projects/PROJ/repos/widgets/commits/{FULL}", m.web)));
}

// ── bounds and errors ──

#[tokio::test]
async fn answers_sort_by_what_the_caller_does_next() {
    let m = Mock::start().await;
    let c = m.client(None);
    let error = |name: &str, msg: &str| serde_json::to_vec(&json!({ "errors": [{ "context": null, "message": msg, "exceptionName": name }] })).unwrap();
    let cases = [
        (401, vec![], error("com.atlassian.bitbucket.auth.IncorrectPasswordAuthenticationException", "Authentication failed.")),
        (401, vec![("x-auserid", "42".to_string())], error("com.atlassian.bitbucket.AuthorisationException", "You are not permitted to access this resource")),
        (401, vec![], error("com.atlassian.bitbucket.AuthorisationException", "You are not permitted to access this resource")),
        (404, vec![], b"<html>Not found</html>".to_vec()),
        (429, vec![("retry-after", "30".to_string())], error("", "Rate limit")),
        (400, vec![], error("com.atlassian.bitbucket.validation.ArgumentValidationException", &format!("bad {TOKEN}"))),
        (503, vec![], b"".to_vec()),
    ];
    for (i, (status, headers, body)) in cases.into_iter().enumerate() {
        m.reply("GET", REPO, vec![Reply { status, headers, body }]);
        let e = c.repository(&repo()).await.unwrap_err();
        match i {
            0 => assert!(matches!(e, ForgeError::Unauthorized), "{e:?}"),
            // A missing permission (the server says who asked) isn't a lost token.
            1 => assert!(matches!(e, ForgeError::Refused { status: 403, .. }), "{e:?}"),
            // Without saying who asked, it may be a revoked token: renewed, never "missing permission" forever.
            2 => assert!(matches!(e, ForgeError::Unauthorized), "{e:?}"),
            3 => assert!(matches!(e, ForgeError::NotFound)),
            4 => assert!(matches!(e, ForgeError::RateLimited { retry_after: Some(d) } if d.as_secs() == 30)),
            5 => assert!(matches!(&e, ForgeError::Refused { status: 400, message } if message.starts_with("bad "))),
            _ => assert!(matches!(e, ForgeError::Transient(_))),
        }
        assert!(!format!("{e} {e:?}").contains(TOKEN));
    }
    let gone = Client::new(reqwest::Client::new(), "http://127.0.0.1:9/bitbucket", Secret::new(TOKEN), None).unwrap();
    assert!(gone.repository(&repo()).await.unwrap_err().retryable());
    for base in ["ftp://host", "https://user:pw@host", "https://host/?q=1", "not a url"] {
        assert!(Client::new(reqwest::Client::new(), base, Secret::new(TOKEN), None).is_err(), "{base}");
    }
}

#[tokio::test]
async fn bodies_pages_and_cursors_are_bounded() {
    let m = Mock::start().await;
    let c = m.client(None);
    m.reply("GET", REPO, vec![Reply { status: 200, headers: vec![], body: vec![b' '; MAX_BODY + 1] }]);
    assert!(matches!(c.repository(&repo()).await, Err(ForgeError::Invalid(_))));
    // More rows than a page holds: the first MAX_PAGE. A next start that doesn't move is the end.
    let rows: Vec<Value> = (0..150).map(|i| repository(&m, "PROJ", &format!("r{i}"), i)).collect();
    m.on("GET", &format!("{REST}/repos"), 200, page(rows, false, Some(0)));
    let p = c.repositories(PageRequest::default()).await.unwrap();
    assert_eq!((p.items.len(), p.next), (code_forge::MAX_PAGE, None));
    // Not saying it's the last isn't saying there's more.
    m.on("GET", &format!("{REST}/repos"), 200, json!({ "values": [], "nextPageStart": 50 }));
    assert_eq!(c.repositories(PageRequest::default()).await.unwrap().next, None);
    for cursor in ["https://evil.example/rest/api/latest/repos?start=2", "-1", "x"] {
        assert!(matches!(c.repositories(PageRequest { cursor: Some(cursor.into()), ..Default::default() }).await, Err(ForgeError::Invalid(_))), "{cursor}");
    }
}

// ── webhooks ──

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/bitbucket-dc/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn headers(key: &str) -> Vec<(String, String)> {
    vec![("X-Event-Key".into(), key.into()), ("X-Request-Id".into(), "c6a9a0f1-3e64-4a8e-9b0e-6f1f2b9f3c11".into())]
}

fn parse(key: &str, body: &[u8]) -> Vec<Event> {
    bitbucket_dc::parse_all(&Headers(&headers(key)), body).unwrap()
}

fn one(key: &str, name: &str) -> Event {
    let mut all = parse(key, &fixture(name));
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

#[test]
fn deliveries_are_verified_by_their_signature() {
    let body = fixture("repo_refs_changed");
    let sig = bitbucket_dc::sign("It's a Secret to Everybody", &body);
    // The same HMAC-SHA256 as Bitbucket Cloud, whose "Manage webhooks" page gives a test vector.
    assert_eq!(bitbucket_dc::sign("It's a Secret to Everybody", b"Hello World!"), "sha256=a4771c39fbe90f317c7824e83ddef3caae9cb3d976c214ace1f2937e133263c9");
    let h = vec![("x-hub-signature".to_string(), sig.clone())];
    bitbucket_dc::verify(&Headers(&h), &body, "It's a Secret to Everybody").unwrap();
    assert!(bitbucket_dc::verify(&Headers(&h), &body, "another secret").is_err());
    assert!(bitbucket_dc::verify(&Headers(&h), b"{}", "It's a Secret to Everybody").is_err());
    assert!(bitbucket_dc::verify(&Headers(&h), &body, "").is_err());
    let sha1 = vec![("X-Hub-Signature".to_string(), sig.replace("sha256=", "sha1="))];
    assert!(bitbucket_dc::verify(&Headers(&sha1), &body, "It's a Secret to Everybody").is_err());
    assert!(bitbucket_dc::verify(&Headers(&[]), &body, "It's a Secret to Everybody").is_err());
    assert_eq!(bitbucket_dc::delivery_id(&Headers(&headers("repo:refs_changed")), b"").as_deref(), Some("c6a9a0f1-3e64-4a8e-9b0e-6f1f2b9f3c11"));
    // Through the dispatch by kind: the delivery's id and repository.
    let h = headers("repo:refs_changed");
    assert_eq!(code_forge::delivery_id(HostKind::BitbucketDc, &Headers(&h), &body), "bitbucket-dc:c6a9a0f1-3e64-4a8e-9b0e-6f1f2b9f3c11");
    assert_eq!(code_forge::delivery_repository(HostKind::BitbucketDc, &Headers(&h), &body).as_deref(), Some("1"));
    assert_eq!(code_forge::delivery_repository(HostKind::BitbucketDc, &Headers(&h), &fixture("pr_opened")).as_deref(), Some("84"));
    assert_eq!(code_forge::delivery_repository(HostKind::BitbucketDc, &Headers(&h), &fixture("repo_modified")).as_deref(), Some("84"));
    assert_eq!(code_forge::kept_headers(HostKind::BitbucketDc), ["X-Event-Key", "X-Request-Id"]);
}

#[test]
fn a_push_is_one_event_per_ref() {
    let mut body: Value = serde_json::from_slice(&fixture("repo_refs_changed")).unwrap();
    // Atlassian's sample moves one branch; a push moves several refs in one delivery.
    body["changes"].as_array_mut().unwrap().extend([
        json!({ "ref": { "id": "refs/tags/v1.0", "displayId": "v1.0", "type": "TAG" }, "refId": "refs/tags/v1.0", "fromHash": "0000000000000000000000000000000000000000", "toHash": "197a3e0d2f9a2b3ed1c4fe5923d5dd701bee9fdd", "type": "ADD" }),
        json!({ "ref": { "id": "refs/heads/old", "displayId": "old", "type": "BRANCH" }, "refId": "refs/heads/old", "fromHash": "197a3e0d2f9a2b3ed1c4fe5923d5dd701bee9fdd", "toHash": "0000000000000000000000000000000000000000", "type": "DELETE" }),
        json!({ "ref": { "id": "refs/notes/commits", "displayId": "commits", "type": "BRANCH" }, "refId": "refs/notes/commits", "fromHash": "0", "toHash": "1", "type": "UPDATE" }),
    ]);
    let all = parse("repo:refs_changed", &serde_json::to_vec(&body).unwrap());
    let pushes: Vec<&PushDraft> = all.iter().map(|e| match e { Event::Push(p) => p, other => panic!("{other:?}") }).collect();
    let [master, tag, old] = &pushes[..] else { panic!("{pushes:?}") };
    assert_eq!(master.ref_name, "refs/heads/master");
    assert_eq!((master.before.as_deref(), master.after.as_deref()), (Some("197a3e0d2f9a2b3ed1c4fe5923d5dd701bee9fdd"), Some("a00945762949b7b787ecabc388c0e20b1b85f0b4")));
    assert_eq!(master.sender.as_deref(), Some("admin"));
    let c = &master.commits[0];
    assert_eq!((c.message.as_str(), c.author_name.as_deref(), c.author_email.as_deref()), ("My commit message", Some("Administrator"), Some("admin@example.com")));
    assert_eq!(c.timestamp.as_deref(), Some("2023-01-11T02:15:28+00:00"));
    assert_eq!((tag.ref_name.as_str(), tag.before.as_deref(), tag.commits.len()), ("refs/tags/v1.0", None, 0));
    assert_eq!((old.ref_name.as_str(), old.after.as_deref()), ("refs/heads/old", None));
}

#[test]
fn pull_request_events_carry_its_state_now() {
    for (key, name, number, state) in [
        ("pr:opened", "pr_opened", 1, ChangeState::Open),
        ("pr:from_ref_updated", "pr_from_ref_updated", 2, ChangeState::Open),
        ("pr:modified", "pr_modified", 1, ChangeState::Open),
        ("pr:merged", "pr_merged", 9, ChangeState::Merged),
        ("pr:declined", "pr_declined", 10, ChangeState::Closed),
        // Its payload still says OPEN.
        ("pr:deleted", "pr_deleted", 10, ChangeState::Closed),
    ] {
        let Event::Change(d) = one(key, name) else { panic!("{key}") };
        assert_eq!((d.number, d.state, d.fork.as_deref(), d.outside, d.head_clone_url.as_deref()), (number, state, None, false, None), "{key}");
    }
    let Event::Change(d) = one("pr:from_ref_updated", "pr_from_ref_updated") else { panic!() };
    assert_eq!((d.head_ref.as_str(), d.head_sha.as_str(), d.base_ref.as_str()), ("pr-webhook", "aab847db240ccae221f8036605b00f777eba95d2", "master"));
    assert_eq!((d.author.as_deref(), d.url.as_deref()), (Some("admin"), Some("http://localhost:7990/bitbucket/projects/GIT/repos/dvcs/pull-requests/2")));

    // Comments: added and edited, the thread they answer, their author's stable id.
    let Event::Comment(c) = one("pr:comment:added", "pr_comment_added") else { panic!() };
    assert_eq!((c.id.as_str(), c.on, c.body.as_str(), c.outside, c.edited), ("62", Thread::Change(11), "I am a PR comment", true, false));
    assert_eq!((c.author.as_deref(), c.author_id.as_deref(), c.thread.as_deref(), c.at.clone()), (Some("admin"), Some("1"), Some("43"), None));
    let Event::Comment(e) = one("pr:comment:edited", "pr_comment_edited") else { panic!() };
    assert_eq!((e.id.as_str(), e.body.as_str(), e.edited), ("62", "I am a PR comment that was edited", true));
    // An inline comment's anchor, as the REST reference's RestComment carries it.
    let mut inline: Value = serde_json::from_slice(&fixture("pr_comment_added")).unwrap();
    inline["comment"]["anchor"] = json!({ "line": 12, "lineType": "REMOVED", "fileType": "FROM", "path": { "components": ["src", "app.rs"], "name": "app.rs", "parent": "src" }, "diffType": "EFFECTIVE" });
    inline.as_object_mut().unwrap().remove("commentParentId");
    let Event::Comment(c) = parse("pr:comment:added", &serde_json::to_vec(&inline).unwrap()).remove(0) else { panic!() };
    assert_eq!((c.at, c.thread), (Some(Position { path: "src/app.rs".into(), side: Side::Old, line: 12, start_line: 12 }), None));

    // Verdicts: each person's status now, named after them; Atlassian's sample of "changes
    // requested" carries either key.
    for (key, name, want) in [
        ("pr:reviewer:approved", "pr_reviewer_approved", Verdict::Approve),
        ("pr:reviewer:unapproved", "pr_reviewer_unapproved", Verdict::Comment),
        ("pr:reviewer:needs_work", "pr_reviewer_needs_work", Verdict::RequestChanges),
        ("pr:reviewer:changes_requested", "pr_reviewer_needs_work", Verdict::RequestChanges),
    ] {
        let Event::Review(r) = one(key, name) else { panic!("{key}") };
        assert_eq!((r.change, r.verdict, r.outside, r.id.as_str(), r.author.as_deref(), r.author_id.as_deref()), (1, want, true, "verdict:2", Some("user"), Some("2")), "{key}");
        assert_eq!(r.head.as_deref(), Some("ef8755f06ee4b28c96a847a95cb8ec8ed6ddd1ca"));
    }
}

#[test]
fn repository_events_and_everything_else() {
    assert_eq!(one("repo:modified", "repo_modified"), Event::Repository(RepositoryChange::Renamed { path: "PROJ/repository2".into() }));
    let mut public: Value = serde_json::from_slice(&fixture("repo_modified")).unwrap();
    public["new"]["slug"] = json!("repository");
    public["new"]["public"] = json!(true);
    assert_eq!(parse("repo:modified", &serde_json::to_vec(&public).unwrap()), [Event::Repository(RepositoryChange::Visibility { private: false })]);
    public["new"]["public"] = json!(false);
    assert_eq!(parse("repo:modified", &serde_json::to_vec(&public).unwrap()), [Event::Ignored("repo:modified".into())]);
    assert_eq!(parse("diagnostics:ping", br#"{"test": true}"#), [Event::Ping]);

    // What roll doesn't subscribe to is logged by its key, unread.
    for key in ["repo:forked", "pr:reviewer:updated", "pr:comment:deleted", "repo:secret_detected", "mirror:repo_synchronized"] {
        assert_eq!(parse(key, b"not json"), [Event::Ignored(key.into())]);
    }
    assert!(matches!(bitbucket_dc::parse_all(&Headers(&[]), b"{}"), Err(ForgeError::Invalid(_))));
    assert!(matches!(bitbucket_dc::parse_all(&Headers(&headers("pr:opened")), b"{}"), Err(ForgeError::Invalid(_))));
    assert!(matches!(bitbucket_dc::parse_all(&Headers(&headers("repo:refs_changed")), b"not json"), Err(ForgeError::Invalid(_))));
}
